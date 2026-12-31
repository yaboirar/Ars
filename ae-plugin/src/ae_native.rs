//! Native After Effects live auto-selection snapshot and Undo-safe AE actions
//! (Zero-copy multi-track Audio switching/mixing via `.ars` AEIO streams, native editable
//! Text-Layer Subtitles, native Remove Black Bars Fill/Fit cropping, and native Batch Rename).
//!
//! Optimized architecture:
//! - Audio switching, mixing (`amix`), and `+ Layer` use tiny (~200-byte) zero-copy `.ars` AEIO
//!   stream pointers (< 100 ms, zero full-file video copy, zero WAV extraction).
//! - `poll_snapshot` omits `c.time` (zero redundant repaints during RAM Preview / scrubbing),
//!   keeps active comp footage anchored when deselected, and only scans `ARS_SUB` comp layers
//!   when the Subtitles tab is active.
//! - Single-pass `unescape_field` preserves Windows paths containing `\n`, `\r`, `\t`, or `|`.
use crate::ae_abi::{AeSuites, kA_Err_NONE, log_line};
use crate::aeio_in::AudioTrackSelection;
use after_effects_sys::{A_char, AEGP_MemHandle};
use ars::media::crop::{CropBox, CropMode};
use ars::media::sub_cues::SubCue;
use std::collections::VecDeque;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static CROP_PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq)]
pub struct AeLayerInfo {
    pub index: i32,
    pub name: String,
    pub source_path: Option<PathBuf>,
    pub item_id: u64,
    pub width: u32,
    pub height: u32,
    pub start_time: f64,
    pub in_point: f64,
    pub out_point: f64,
    pub stretch: f64,
    pub is_comp: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AeProjItemInfo {
    pub item_id: u64,
    pub name: String,
    pub source_path: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub is_comp: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AeSubLayer {
    pub layer_index: i32,
    /// `> 0` when this cue is a keyframe on a single `ARS_SUB_KEYED` text layer; `0` for legacy per-cue layers.
    pub key_index: i32,
    pub name: String,
    pub text: String,
    pub in_point: f64,
    pub out_point: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveFootage {
    pub path: PathBuf,
    pub label: String,
    pub item_id: u64,
    pub width: u32,
    pub height: u32,
    pub layer_index: Option<i32>,
    pub layer_start_time: f64,
    pub layer_in_point: f64,
    pub layer_out_point: f64,
    pub layer_stretch: f64,
}

/// Maps source-media subtitle cues into After Effects composition time for a trimmed/slid/stretched
/// layer, returning ONLY cues genuinely belonging to `[in_point, out_point]` (dropping tiny < 0.15s
/// boundary slivers from previous/next scenes so stray dialogue never leaks into a cut).
pub fn clip_cues_to_layer(
    cues: &[SubCue],
    start_time: f64,
    in_point: f64,
    out_point: f64,
    stretch: f64,
) -> Vec<SubCue> {
    if cues.is_empty() || out_point <= in_point + 0.01 {
        return Vec::new();
    }
    let scale = if stretch.is_finite() && stretch.abs() > 0.01 {
        stretch / 100.0
    } else {
        1.0
    };
    let mut out = Vec::new();
    for c in cues {
        let mut s = start_time + c.start_secs * scale;
        let mut e = start_time + c.end_secs * scale;
        if e < s {
            std::mem::swap(&mut s, &mut e);
        }
        let orig_dur = (e - s).max(0.04);
        if e <= in_point + 0.01 || s >= out_point - 0.01 {
            continue;
        }
        let cs = s.max(in_point);
        let ce = e.min(out_point);
        let vis_dur = ce - cs;
        // Skip tiny boundary tails (< 150 ms and < 50% of original cue) from adjacent scenes.
        if vis_dur < 0.15 && vis_dur < orig_dur * 0.5 {
            continue;
        }
        out.push(SubCue {
            start_secs: cs,
            end_secs: ce.max(cs + 0.04),
            text: c.text.clone(),
        });
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AeSnapshot {
    pub comp_name: Option<String>,
    pub comp_width: u32,
    pub comp_height: u32,
    pub comp_fps: f64,
    pub selected_layers: Vec<AeLayerInfo>,
    pub selected_items: Vec<AeProjItemInfo>,
    pub sub_layers: Vec<AeSubLayer>,
    /// Lightweight signature `(sub_layer_index, num_keys_or_legacy_layers)` so `idle_hook` never
    /// polls `Source Text` repeatedly when unchanged.
    pub sub_sig: (i32, i32),
    pub active_footage: Option<ActiveFootage>,
    /// Primary editable comp layer (selected layer or first footage/comp layer in the active comp).
    pub primary_layer: Option<AeLayerInfo>,
    /// Active native `ARS Audio Track` effect selections detected in the comp (`item_id -> selection`).
    pub linked_main_audio: Vec<(u64, AudioTrackSelection)>,
    /// Footage `item_id`s in the active comp that have the native `ARS Subtitles` effect applied.
    pub embedded_sub_items: Vec<u64>,
}

#[derive(Clone, Debug)]
pub enum AeAction {
    Refresh,
    ApplyAudioSelection {
        source_path: PathBuf,
        item_id: u64,
        selection: AudioTrackSelection,
        duration_secs: f64,
        layer_index: Option<i32>,
        prewarm_secs: f64,
    },
    AddAudioLayers {
        source_path: PathBuf,
        item_id: u64,
        tracks: Vec<usize>,
        duration_secs: f64,
        layer_index: Option<i32>,
    },
    ApplyEmbeddedSubtitles {
        source_path: PathBuf,
        item_id: u64,
        layer_index: Option<i32>,
        /// `0` = external loaded file cues; `1..=16` = embedded stream track number.
        track_1based: i32,
        external_cues: Option<Vec<SubCue>>,
        primed_embedded_cues: Option<Vec<SubCue>>,
        font_size: f32,
        y_percent: f32,
        outline: f32,
    },
    RemoveEmbeddedSubtitles {
        source_path: PathBuf,
        item_id: u64,
        layer_index: Option<i32>,
    },
    AddSubtitles {
        cues: Vec<SubCue>,
        font_size: f32,
        y_percent: f32,
        outline: f32,
        offset_secs: f64,
        clip_in_point: f64,
    },
    UpdateSubtitleStyle {
        font_size: f32,
        y_percent: f32,
        outline: f32,
    },
    UpdateSubtitleText {
        layer_index: i32,
        key_index: i32,
        new_text: String,
    },
    JumpToTime {
        secs: f64,
    },
    DeleteSubtitle {
        layer_index: i32,
        key_index: i32,
    },
    DeleteAllSubtitles,
    QueryCropFocus {
        target_key: String,
        layer_index: Option<i32>,
        fallback_path: Option<PathBuf>,
        duration_secs: f64,
        src_w: u32,
        src_h: u32,
    },
    ApplyCrop {
        crop: CropBox,
        mode: CropMode,
        resize_comp: bool,
        fallback_layer_index: Option<i32>,
    },
    ResetCrop {
        fallback_layer_index: Option<i32>,
    },
}

#[derive(Clone, Debug)]
pub enum CropFocusPayload {
    VideoFile {
        target_key: String,
        path: PathBuf,
        duration_secs: f64,
        src_w: u32,
        src_h: u32,
        focus_secs: Option<f64>,
    },
    CompFrame {
        target_key: String,
        png_path: PathBuf,
        src_w: u32,
        src_h: u32,
    },
}

#[derive(Clone, Debug)]
pub struct AeFeedback {
    pub message: String,
    pub is_error: bool,
    pub active_audio: Option<(PathBuf, AudioTrackSelection)>,
    pub crop_focus: Option<CropFocusPayload>,
}

impl AeFeedback {
    fn ok(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_error: false,
            active_audio: None,
            crop_focus: None,
        }
    }

    fn err(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_error: true,
            active_audio: None,
            crop_focus: None,
        }
    }
}

pub struct AeNativeBridge {
    snapshot: Mutex<AeSnapshot>,
    actions: Mutex<VecDeque<AeAction>>,
    feedback: Mutex<Vec<AeFeedback>>,
    want_subtitles: AtomicBool,
}

impl AeNativeBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            snapshot: Mutex::new(AeSnapshot::default()),
            actions: Mutex::new(VecDeque::new()),
            feedback: Mutex::new(Vec::new()),
            want_subtitles: AtomicBool::new(false),
        })
    }

    pub fn set_want_subtitles(&self, want: bool) -> bool {
        self.want_subtitles.swap(want, Ordering::Relaxed) != want
    }

    pub fn want_subtitles(&self) -> bool {
        self.want_subtitles.load(Ordering::Relaxed)
    }

    pub fn submit(&self, action: AeAction) {
        let mut q = self.actions.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(action, AeAction::UpdateSubtitleStyle { .. }) {
            q.retain(|a| !matches!(a, AeAction::UpdateSubtitleStyle { .. }));
        }
        q.push_back(action);
    }

    pub fn take_actions(&self) -> Vec<AeAction> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }

    pub fn update_snapshot(&self, snap: AeSnapshot) -> bool {
        let mut g = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if *g != snap {
            *g = snap;
            true
        } else {
            false
        }
    }

    pub fn snapshot(&self) -> AeSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn push_feedback(&self, fb: AeFeedback) {
        self.feedback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(fb);
    }

    pub fn poll_feedback(&self) -> Vec<AeFeedback> {
        std::mem::take(&mut *self.feedback.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Escapes a Rust string into a safe ES3 double-quoted JavaScript string literal.
fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if (c as u32) > 0x7E => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Single-pass unescaper matching `esc()` in `SNAPSHOT_JS`.
/// Properly distinguishes `\\n` (literal `\n` in Windows paths like `D:\new\clip.mkv`) from `\n`.
fn unescape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('|') => out.push('|'),
                Some('n') => out.push('\n'),
                Some('r') => {}
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

unsafe fn exec_script(suites: &AeSuites, script: &str) -> Result<String, String> {
    let Some(util) = suites.utility else {
        return Err("AEGP Utility Suite unavailable".into());
    };
    let Some(exec_fn) = (unsafe { (*util).AEGP_ExecuteScript }) else {
        return Err("AEGP_ExecuteScript unavailable".into());
    };
    let c_script = CString::new(script).map_err(|_| "Invalid script NUL byte".to_owned())?;
    let mut res_mem: AEGP_MemHandle = ptr::null_mut();
    let mut err_mem: AEGP_MemHandle = ptr::null_mut();
    let err = unsafe {
        exec_fn(
            suites.plugin_id,
            c_script.as_ptr() as *const A_char,
            0,
            &mut res_mem,
            &mut err_mem,
        )
    };
    let res_str = unsafe { take_cstr_mem(suites, res_mem) }.unwrap_or_default();
    let err_str = unsafe { take_cstr_mem(suites, err_mem) }.unwrap_or_default();
    if err != kA_Err_NONE || !err_str.is_empty() {
        Err(if err_str.is_empty() {
            format!("AE script error {err}")
        } else {
            err_str
        })
    } else {
        Ok(res_str)
    }
}

unsafe fn take_cstr_mem(suites: &AeSuites, mem: AEGP_MemHandle) -> Option<String> {
    if mem.is_null() {
        return None;
    }
    let lock = unsafe { (*suites.memory).AEGP_LockMemHandle }?;
    let unlock = unsafe { (*suites.memory).AEGP_UnlockMemHandle }?;
    let free = unsafe { (*suites.memory).AEGP_FreeMemHandle }?;
    let mut raw: *mut std::ffi::c_void = ptr::null_mut();
    let out = if unsafe { lock(mem, &mut raw) } == kA_Err_NONE && !raw.is_null() {
        let p = raw as *const u8;
        let mut len = 0usize;
        while len < 512_000 && unsafe { *p.add(len) } != 0 {
            len += 1;
        }
        let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, len) }).into_owned();
        let _ = unsafe { unlock(mem) };
        Some(s)
    } else {
        None
    };
    let _ = unsafe { free(mem) };
    out
}

/// Reads AE's live active comp, selected layers, selected project items, and lightweight
/// subtitle signature in one ultra-fast (< 1.5 ms) read-only ES3 call — never reads `Source Text`.
pub unsafe fn poll_snapshot(suites: &AeSuites) -> AeSnapshot {
    const JS_FAST: &str = r#"(function(){
function esc(s){return String(s||"").replace(/\\/g,"\\\\").replace(/\|/g,"\\|").replace(/\r/g,"").replace(/\n/g,"\\n").replace(/\t/g,"\\t");}
function findFile(src,d){
  if(!src||d>3)return "";
  try{
    if((src instanceof FootageItem)&&src.file)return src.file.fsName;
    if(src instanceof CompItem){
      var n=Math.min(src.numLayers,32);
      for(var pass=0;pass<2;pass++){
        for(var m=1;m<=n;m++){
          var cl=src.layer(m);
          if(!cl||(pass===0&&!cl.enabled))continue;
          var f=findFile(cl.source,d+1);
          if(f!=="")return f;
        }
      }
    }
  }catch(e){}
  return "";
}
var out=[];
var p=app.project;
if(!p){return "";}
var c=p.activeItem;
if(c && (c instanceof CompItem)){
  out.push("C|"+esc(c.name)+"|"+c.width+"|"+c.height+"|"+c.frameRate);
  var sl=c.selectedLayers;
  for(var i=0;i<sl.length;i++){
    var l=sl[i];
    var fp="";
    var iid=0;
    var w=l.width||0;
    var h=l.height||0;
    var isComp=0;
    try{
      if(l.source){
        iid=l.source.id||0;
        isComp=(l.source instanceof CompItem)?1:0;
        if((l.source instanceof FootageItem)&&l.source.file){fp=l.source.file.fsName;}
        else if(isComp){fp=findFile(l.source,0);}
        if(l.source.width){w=l.source.width;}
        if(l.source.height){h=l.source.height;}
      }
    }catch(e){}
    out.push("L|"+l.index+"|"+esc(l.name)+"|"+esc(fp)+"|"+iid+"|"+w+"|"+h+"|"+l.inPoint+"|"+l.outPoint+"|"+isComp+"|"+l.startTime+"|"+(l.stretch||100));
  }
  var maxScan=Math.min(c.numLayers,64);
  var foundFallback=false;
  var fallbackComp=null;
  var subLayerIdx=0;
  var subKeyCount=0;
  var legacySubCount=0;
  for(var k=1;k<=maxScan;k++){
    var ly=c.layer(k);
    var cm=ly.comment||"";
    if((cm==="ARS_SUB_MARKED"||cm==="ARS_SUB_KEYED") && subLayerIdx===0){
      subLayerIdx=ly.index;
      try{
        subKeyCount=(cm==="ARS_SUB_MARKED")?(ly.property("ADBE Marker").numKeys||0):(((ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text")).numKeys||0);
      }catch(e){}
      continue;
    }
    if(cm==="ARS_SUB"){
      legacySubCount++;
      continue;
    }
    var fiid=0;var ffp="";var fw=ly.width||0;var fh=ly.height||0;var fisComp=0;
    try{
      if(ly.source){
        fiid=ly.source.id||0;
        if((ly.source instanceof FootageItem)&&ly.source.file){
          ffp=ly.source.file.fsName;
        }else if(ly.source instanceof CompItem){
          fisComp=1;
        }
        if(ly.source.width){fw=ly.source.width;}
        if(ly.source.height){fh=ly.source.height;}
      }
    }catch(e){}
    if(fiid>0 && fisComp===0){
      try{
        var fxP=ly.property("ADBE Effect Parade");
        var afx=fxP?fxP.property("ARS Audio Track"):null;
        if(afx){
          var act=[];
          for(var t=1;t<=8;t++){if(afx.property(t).value){act.push(t-1);}}
          if(act.length>0){out.push("M|"+fiid+"|"+act.join(","));}
        }
        var sfx=fxP?fxP.property("ARS Subtitles"):null;
        if(sfx){out.push("E|"+fiid);}
      }catch(e){}
    }
    if(!foundFallback && cm.indexOf("ARS_AUD")!==0){
      if(fisComp===0 && ffp!==""){
        out.push("F|"+ly.index+"|"+esc(ly.name)+"|"+esc(ffp)+"|"+fiid+"|"+fw+"|"+fh+"|"+ly.inPoint+"|"+ly.outPoint+"|0|"+ly.startTime+"|"+(ly.stretch||100));
        foundFallback=true;
      }else if(fisComp===1 && !fallbackComp){
        fallbackComp="F|"+ly.index+"|"+esc(ly.name)+"|"+esc(findFile(ly.source,0))+"|"+fiid+"|"+fw+"|"+fh+"|"+ly.inPoint+"|"+ly.outPoint+"|1|"+ly.startTime+"|"+(ly.stretch||100);
      }
    }
  }
  if(subLayerIdx>0){out.push("K|"+subLayerIdx+"|"+subKeyCount);}
  else if(legacySubCount>0){out.push("K|0|"+legacySubCount);}
  if(!foundFallback && fallbackComp){out.push(fallbackComp);}
}
var sel=p.selection;
if(sel){
  for(var j=0;j<sel.length;j++){
    var it=sel[j];
    var fp2="";
    var isC=(it instanceof CompItem)?1:0;
    try{if(it instanceof FootageItem && it.file){fp2=it.file.fsName;}}catch(e){}
    out.push("I|"+(it.id||0)+"|"+esc(it.name)+"|"+esc(fp2)+"|"+(it.width||0)+"|"+(it.height||0)+"|"+isC);
  }
}
return out.join("\n");
})();"#;

    let Ok(raw) = (unsafe { exec_script(suites, JS_FAST) }) else {
        return AeSnapshot::default();
    };
    parse_snapshot_lines(&raw)
}

/// One-shot read of subtitle cues from the active comp (called ONLY when `sub_sig` changes,
/// never on every idle timer tick). Supports both single keyframed `ARS_SUB_KEYED` layers and
/// legacy per-cue `ARS_SUB` layers.
pub unsafe fn poll_subtitle_cues(suites: &AeSuites) -> Vec<AeSubLayer> {
    const JS_SUBS: &str = r#"(function(){
function esc(s){return String(s||"").replace(/\\/g,"\\\\").replace(/\|/g,"\\|").replace(/\r/g,"").replace(/\n/g,"\\n").replace(/\t/g,"\\t");}
var p=app.project;if(!p)return "";
var c=p.activeItem;if(!c||!(c instanceof CompItem))return "";
var out=[];
var maxL=Math.min(c.numLayers,64);
for(var k=1;k<=maxL;k++){
  var ly=c.layer(k);
  var cm=ly.comment||"";
  if(cm==="ARS_SUB_MARKED"){
    try{
      var mk=ly.property("ADBE Marker");
      var nk=mk.numKeys||0;
      for(var i=1;i<=nk;i++){
        var mv=mk.keyValue(i);
        var txt=String(mv.comment||"");
        if(txt==="")continue;
        var t0=mk.keyTime(i);
        var t1=t0+Math.max(0.04,mv.duration||0);
        out.push("S|"+ly.index+"|"+i+"|"+esc(ly.name)+"|"+esc(txt)+"|"+t0+"|"+t1);
      }
    }catch(e){}
    return out.join("\n");
  }
  if(cm==="ARS_SUB_KEYED"){
    try{
      var tp=(ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text");
      var nk2=tp.numKeys||0;
      for(var j2=1;j2<=nk2;j2++){
        var txt2=String(tp.keyValue(j2).text||"");
        if(txt2==="")continue;
        var s0=tp.keyTime(j2);
        var s1=(j2<nk2)?tp.keyTime(j2+1):ly.outPoint;
        out.push("S|"+ly.index+"|"+j2+"|"+esc(ly.name)+"|"+esc(txt2)+"|"+s0+"|"+s1);
      }
    }catch(e){}
    return out.join("\n");
  }
}
var maxLegacy=Math.min(c.numLayers,800);
for(var j=1;j<=maxLegacy;j++){
  var l2=c.layer(j);
  if((l2.comment||"")==="ARS_SUB"){
    var t2="";
    try{var tpL=(l2.property("ADBE Text Properties")&&l2.property("ADBE Text Properties").property("ADBE Text Document"))||l2.property("Source Text");t2=tpL.value.text;}catch(e){}
    out.push("S|"+l2.index+"|0|"+esc(l2.name)+"|"+esc(t2)+"|"+l2.inPoint+"|"+l2.outPoint);
  }
}
return out.join("\n");
})();"#;

    let Ok(raw) = (unsafe { exec_script(suites, JS_SUBS) }) else {
        return Vec::new();
    };
    let mut subs = Vec::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.first().copied() == Some("S") && parts.len() >= 7 {
            subs.push(AeSubLayer {
                layer_index: parts[1].parse().unwrap_or(0),
                key_index: parts[2].parse().unwrap_or(0),
                name: unescape_field(parts[3]),
                text: unescape_field(parts[4]),
                in_point: parts[5].parse().unwrap_or(0.0),
                out_point: parts[6].parse().unwrap_or(0.0),
            });
        }
    }
    subs
}

fn parse_snapshot_lines(raw: &str) -> AeSnapshot {
    let mut snap = AeSnapshot::default();
    let mut fallback_layer: Option<AeLayerInfo> = None;
    for line in raw.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        match parts.first().copied() {
            Some("C") if parts.len() >= 5 => {
                snap.comp_name = Some(unescape_field(parts[1]));
                snap.comp_width = parts[2].parse().unwrap_or(0);
                snap.comp_height = parts[3].parse().unwrap_or(0);
                snap.comp_fps = parts[4].parse().unwrap_or(24.0);
            }
            Some("L") if parts.len() >= 9 => {
                let fp = unescape_field(parts[3]);
                let source_path = (!fp.is_empty()).then(|| PathBuf::from(fp));
                let in_pt = parts[7].parse().unwrap_or(0.0);
                let out_pt = parts[8].parse().unwrap_or(0.0);
                snap.selected_layers.push(AeLayerInfo {
                    index: parts[1].parse().unwrap_or(0),
                    name: unescape_field(parts[2]),
                    source_path,
                    item_id: parts[4].parse().unwrap_or(0),
                    width: parts[5].parse().unwrap_or(0),
                    height: parts[6].parse().unwrap_or(0),
                    start_time: parts.get(10).and_then(|s| s.parse().ok()).unwrap_or(in_pt),
                    in_point: in_pt,
                    out_point: out_pt,
                    stretch: parts.get(11).and_then(|s| s.parse().ok()).unwrap_or(100.0),
                    is_comp: parts.get(9).copied() == Some("1"),
                });
            }
            Some("F") if parts.len() >= 9 && fallback_layer.is_none() => {
                let fp = unescape_field(parts[3]);
                let source_path = (!fp.is_empty()).then(|| PathBuf::from(fp));
                let in_pt = parts[7].parse().unwrap_or(0.0);
                let out_pt = parts[8].parse().unwrap_or(0.0);
                fallback_layer = Some(AeLayerInfo {
                    index: parts[1].parse().unwrap_or(0),
                    name: unescape_field(parts[2]),
                    source_path,
                    item_id: parts[4].parse().unwrap_or(0),
                    width: parts[5].parse().unwrap_or(0),
                    height: parts[6].parse().unwrap_or(0),
                    start_time: parts.get(10).and_then(|s| s.parse().ok()).unwrap_or(in_pt),
                    in_point: in_pt,
                    out_point: out_pt,
                    stretch: parts.get(11).and_then(|s| s.parse().ok()).unwrap_or(100.0),
                    is_comp: parts.get(9).copied() == Some("1"),
                });
            }
            Some("M") if parts.len() >= 3 => {
                if let (Ok(iid), Some(sel)) = (
                    parts[1].parse::<u64>(),
                    AudioTrackSelection::parse_csv(parts[2]),
                ) {
                    snap.linked_main_audio.push((iid, sel));
                }
            }
            Some("E") if parts.len() >= 2 => {
                if let Ok(iid) = parts[1].parse::<u64>() {
                    snap.embedded_sub_items.push(iid);
                }
            }
            Some("K") if parts.len() >= 3 => {
                snap.sub_sig = (parts[1].parse().unwrap_or(0), parts[2].parse().unwrap_or(0));
            }
            Some("I") if parts.len() >= 7 => {
                let fp = unescape_field(parts[3]);
                let source_path = (!fp.is_empty()).then(|| PathBuf::from(fp));
                snap.selected_items.push(AeProjItemInfo {
                    item_id: parts[1].parse().unwrap_or(0),
                    name: unescape_field(parts[2]),
                    source_path,
                    width: parts[4].parse().unwrap_or(0),
                    height: parts[5].parse().unwrap_or(0),
                    is_comp: parts[6] == "1",
                });
            }
            _ => {}
        }
    }

    snap.primary_layer = snap
        .selected_layers
        .first()
        .cloned()
        .or_else(|| fallback_layer.clone());

    if let Some(l) = snap
        .selected_layers
        .iter()
        .find(|l| !l.is_comp && l.source_path.as_ref().is_some_and(|p| p.is_file()))
        && let Some(path) = &l.source_path
    {
        snap.active_footage = Some(ActiveFootage {
            path: path.clone(),
            label: l.name.clone(),
            item_id: l.item_id,
            width: l.width,
            height: l.height,
            layer_index: Some(l.index),
            layer_start_time: l.start_time,
            layer_in_point: l.in_point,
            layer_out_point: l.out_point,
            layer_stretch: l.stretch,
        });
    } else if let Some(it) = snap
        .selected_items
        .iter()
        .find(|i| !i.is_comp && i.source_path.as_ref().is_some_and(|p| p.is_file()))
        && let Some(path) = &it.source_path
    {
        snap.active_footage = Some(ActiveFootage {
            path: path.clone(),
            label: it.name.clone(),
            item_id: it.item_id,
            width: it.width,
            height: it.height,
            layer_index: None,
            layer_start_time: 0.0,
            layer_in_point: 0.0,
            layer_out_point: 0.0,
            layer_stretch: 100.0,
        });
    } else if let Some(l) = fallback_layer
        && !l.is_comp
        && let Some(path) = &l.source_path
        && path.is_file()
    {
        snap.active_footage = Some(ActiveFootage {
            path: path.clone(),
            label: l.name,
            item_id: l.item_id,
            width: l.width,
            height: l.height,
            layer_index: Some(l.index),
            layer_start_time: l.start_time,
            layer_in_point: l.in_point,
            layer_out_point: l.out_point,
            layer_stretch: l.stretch,
        });
    }

    snap
}

/// Executes an instant (<50 ms) [`AeAction`] natively on After Effects' main thread.
pub unsafe fn execute_action(suites: &AeSuites, action: AeAction) -> Option<AeFeedback> {
    match action {
        AeAction::Refresh => None,
        AeAction::ApplyAudioSelection {
            source_path,
            item_id,
            selection,
            duration_secs,
            layer_index,
            prewarm_secs,
        } => Some(unsafe {
            apply_audio_selection(
                suites,
                &source_path,
                item_id,
                &selection,
                duration_secs,
                layer_index,
                prewarm_secs,
            )
        }),
        AeAction::AddAudioLayers {
            source_path,
            item_id,
            tracks,
            duration_secs,
            layer_index,
        } => Some(unsafe {
            add_audio_layers(
                suites,
                &source_path,
                item_id,
                &tracks,
                duration_secs,
                layer_index,
            )
        }),
        AeAction::ApplyEmbeddedSubtitles {
            source_path,
            item_id,
            layer_index,
            track_1based,
            external_cues,
            primed_embedded_cues,
            font_size,
            y_percent,
            outline,
        } => Some(unsafe {
            apply_embedded_subtitles(
                suites,
                &source_path,
                item_id,
                layer_index,
                track_1based,
                external_cues,
                primed_embedded_cues,
                font_size,
                y_percent,
                outline,
            )
        }),
        AeAction::RemoveEmbeddedSubtitles {
            source_path,
            item_id,
            layer_index,
        } => Some(unsafe { remove_embedded_subtitles(suites, &source_path, item_id, layer_index) }),
        AeAction::AddSubtitles {
            cues,
            font_size,
            y_percent,
            outline,
            offset_secs,
            clip_in_point,
        } => Some(unsafe {
            add_subtitles(
                suites,
                &cues,
                font_size,
                y_percent,
                outline,
                offset_secs,
                clip_in_point,
            )
        }),
        AeAction::UpdateSubtitleStyle {
            font_size,
            y_percent,
            outline,
        } => {
            unsafe { update_subtitle_style(suites, font_size, y_percent, outline) };
            None
        }
        AeAction::UpdateSubtitleText {
            layer_index,
            key_index,
            new_text,
        } => Some(unsafe { update_subtitle_text(suites, layer_index, key_index, &new_text) }),
        AeAction::JumpToTime { secs } => {
            let js = format!(
                "(function(){{var c=app.project&&app.project.activeItem;if(c&&(c instanceof CompItem)){{c.time={secs:.4};}}}})();"
            );
            let _ = unsafe { exec_script(suites, &js) };
            None
        }
        AeAction::DeleteSubtitle {
            layer_index,
            key_index,
        } => Some(unsafe { delete_subtitle(suites, layer_index, key_index) }),
        AeAction::DeleteAllSubtitles => Some(unsafe { delete_all_subtitles(suites) }),
        AeAction::QueryCropFocus {
            target_key,
            layer_index,
            fallback_path,
            duration_secs,
            src_w,
            src_h,
        } => Some(unsafe {
            query_crop_focus(
                suites,
                target_key,
                layer_index,
                fallback_path,
                duration_secs,
                src_w,
                src_h,
            )
        }),
        AeAction::ApplyCrop {
            crop,
            mode,
            resize_comp,
            fallback_layer_index,
        } => Some(unsafe { apply_crop(suites, crop, mode, resize_comp, fallback_layer_index) }),
        AeAction::ResetCrop {
            fallback_layer_index,
        } => Some(unsafe { reset_crop(suites, fallback_layer_index) }),
    }
}

unsafe fn apply_audio_selection(
    suites: &AeSuites,
    source_path: &Path,
    item_id: u64,
    selection: &AudioTrackSelection,
    _duration_secs: f64,
    layer_index: Option<i32>,
    prewarm_secs: f64,
) -> AeFeedback {
    let label = selection.short_label();
    let is_default_t1 = *selection == AudioTrackSelection::Single(0);

    // Pre-warm our persistent streaming audio pipe in the background BEFORE AE evaluates
    // `PF_Cmd_AUDIO_RENDER` so track switches on MKV/MP4/MOV have zero audio hiccup and
    // NEVER purge AE's video frame cache or reload footage!
    if !is_default_t1 {
        crate::audio_fx::prewarm_stream(source_path, selection, prewarm_secs);
    }

    // Native AE Audio Effect (`Effect -> Audio -> Ars Audio Track`) applied directly onto the
    // layer in-place for ALL containers (MKV, AVI, WebM, MP4, MOV, etc.) — zero reload(),
    // zero video cache purge, zero custom files, zero extra layers!
    let target_idx = layer_index.unwrap_or(0);
    let indices = selection.to_indices();
    let mut vals_js = String::from("[");
    for t in 0..8usize {
        if t > 0 {
            vals_js.push(',');
        }
        vals_js.push(if indices.contains(&t) { '1' } else { '0' });
    }
    vals_js.push(']');

    let fx_match = js_str(crate::audio_fx::FX_MATCH_NAME);
    let remove_fx = if is_default_t1 { "true" } else { "false" };
    let js = format!(
        r#"(function(){{
var p=app.project;if(!p)return "No project";
var c=p.activeItem;if(!c||!(c instanceof CompItem))return "Open a composition first";
var vals={vals_js};
app.beginUndoGroup("Ars: Apply Audio Track");
try{{
  var orig=null;
  if({target_idx}>=1 && {target_idx}<=c.numLayers){{
    var cand=c.layer({target_idx});
    if(cand && (!cand.source || cand.source.id==={item_id} || {item_id}===0)){{orig=cand;}}
  }}
  if(!orig && {item_id}>0){{
    for(var k=1;k<=c.numLayers;k++){{
      var l=c.layer(k);
      if(l.source && l.source.id==={item_id}){{orig=l;break;}}
    }}
  }}
  if(!orig)return "Select a video layer in the comp";
  var fxParade=orig.property("ADBE Effect Parade");
  if(!fxParade)return "Layer does not support audio effects";
  var fx=fxParade.property({fx_match});
  if({remove_fx}){{
    if(fx){{fx.remove();}}
    if(orig.hasAudio){{orig.audioEnabled=true;}}
  }}else{{
    if(!fx){{fx=fxParade.addProperty({fx_match});}}
    if(!fx)return "Ars Audio Track effect not registered";
    for(var i=0;i<8;i++){{fx.property(i+1).setValue(vals[i]);}}
    if(orig.hasAudio){{orig.audioEnabled=true;}}
  }}
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );

    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback {
            message: if is_default_t1 {
                "Audio -> Track 1 (original).".into()
            } else {
                format!("Audio -> {label} (Effect Controls).")
            },
            is_error: false,
            active_audio: Some((source_path.to_path_buf(), selection.clone())),
            crop_focus: None,
        },
        Ok(msg) | Err(msg) => {
            log_line(&format!("apply_audio_selection failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn add_audio_layers(
    suites: &AeSuites,
    _source_path: &Path,
    item_id: u64,
    tracks: &[usize],
    _duration_secs: f64,
    layer_index: Option<i32>,
) -> AeFeedback {
    if tracks.is_empty() {
        return AeFeedback::err("Check at least one track first.");
    }
    let tracks_js: String = format!(
        "[{}]",
        tracks
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    let target_idx = layer_index.unwrap_or(0);
    let mute_orig = if tracks.contains(&0) { "true" } else { "false" };
    let fx_match = js_str(crate::audio_fx::FX_MATCH_NAME);
    let js = format!(
        r#"(function(){{
var p=app.project;if(!p)return "No project";
var c=p.activeItem;if(!c||!(c instanceof CompItem))return "Open a composition first";
var list={tracks_js};
app.beginUndoGroup("Ars: Split Audio Track Layers");
try{{
  var orig=null;
  if({target_idx}>=1 && {target_idx}<=c.numLayers){{
    var cand=c.layer({target_idx});
    if(cand && (!cand.source || cand.source.id==={item_id} || {item_id}===0)){{orig=cand;}}
  }}
  if(!orig && {item_id}>0){{
    for(var k=1;k<=c.numLayers;k++){{
      var l=c.layer(k);
      if(l.source && l.source.id==={item_id}){{orig=l;break;}}
    }}
  }}
  if(!orig)return "Select a video layer in the comp";
  var anchor=orig;
  for(var n=0;n<list.length;n++){{
    var tIdx=list[n];
    var ly=orig.duplicate();
    ly.enabled=false;
    ly.audioEnabled=true;
    ly.moveAfter(anchor);
    anchor=ly;
    ly.name=orig.name+" [Track "+(tIdx+1)+"]";
    ly.comment="ARS_AUD_LAYER:{item_id}";
    var fxParade=ly.property("ADBE Effect Parade");
    if(fxParade){{
      var fx=fxParade.property({fx_match});
      if(tIdx===0){{
        if(fx){{fx.remove();}}
      }}else{{
        if(!fx){{fx=fxParade.addProperty({fx_match});}}
        if(fx){{
          for(var i=0;i<8;i++){{fx.property(i+1).setValue(i===tIdx?1:0);}}
        }}
      }}
    }}
  }}
  if({mute_orig} && orig.hasAudio){{orig.audioEnabled=false;}}
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );

    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok(if tracks.len() == 1 {
            format!("Added Track {} layer.", tracks[0] + 1)
        } else {
            format!("Added {} audio track layers.", tracks.len())
        }),
        Ok(msg) | Err(msg) => {
            log_line(&format!("add_audio_layers failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn apply_embedded_subtitles(
    suites: &AeSuites,
    source_path: &Path,
    item_id: u64,
    layer_index: Option<i32>,
    track_1based: i32,
    external_cues: Option<Vec<SubCue>>,
    primed_embedded_cues: Option<Vec<SubCue>>,
    font_size: f32,
    y_percent: f32,
    outline: f32,
) -> AeFeedback {
    if let Some(cues) = external_cues {
        crate::sub_fx::set_external_cues(source_path, cues);
    }
    if track_1based >= 1
        && let Some(cues) = primed_embedded_cues
    {
        crate::sub_fx::prime_embedded_cues(source_path, (track_1based - 1) as usize, cues);
    }
    let target_idx = layer_index.unwrap_or(0);
    let fx_match = js_str(crate::sub_fx::SUB_FX_MATCH_NAME);
    let fs = font_size.clamp(12.0, 200.0);
    let yp = y_percent.clamp(10.0, 98.0);
    let ol = outline.clamp(0.0, 12.0);
    let trk = track_1based.clamp(0, 16);

    let js = format!(
        r#"(function(){{
var p=app.project;if(!p)return "No project";
var c=p.activeItem;if(!c||!(c instanceof CompItem))return "Open a composition first";
app.beginUndoGroup("Ars: Embedded Subtitles");
try{{
  var orig=null;
  if({target_idx}>=1 && {target_idx}<=c.numLayers){{
    var cand=c.layer({target_idx});
    if(cand && (!cand.source || cand.source.id==={item_id} || {item_id}===0)){{orig=cand;}}
  }}
  if(!orig && {item_id}>0){{
    for(var k=1;k<=c.numLayers;k++){{
      var l=c.layer(k);
      if(l.source && l.source.id==={item_id}){{orig=l;break;}}
    }}
  }}
  if(!orig)return "Select a video layer in the comp";
  var fxParade=orig.property("ADBE Effect Parade");
  if(!fxParade)return "Layer does not support video effects";
  var fx=fxParade.property({fx_match});
  if(!fx){{fx=fxParade.addProperty({fx_match});}}
  if(!fx)return "Ars Subtitles effect not registered";
  fx.property(1).setValue(1);
  fx.property(2).setValue({trk});
  fx.property(3).setValue({fs:.1});
  fx.property(4).setValue({yp:.1});
  fx.property(5).setValue({ol:.1});
  fx.enabled=false;
  fx.enabled=true;
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );

    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok("Subtitles active in Effect Controls (no layers)."),
        Ok(msg) | Err(msg) => {
            log_line(&format!("apply_embedded_subtitles failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn remove_embedded_subtitles(
    suites: &AeSuites,
    source_path: &Path,
    item_id: u64,
    layer_index: Option<i32>,
) -> AeFeedback {
    crate::sub_fx::clear_external_cues(source_path);
    let target_idx = layer_index.unwrap_or(0);
    let fx_match = js_str(crate::sub_fx::SUB_FX_MATCH_NAME);
    let js = format!(
        r#"(function(){{
var p=app.project;if(!p)return "No project";
var c=p.activeItem;if(!c||!(c instanceof CompItem))return "Open a composition first";
app.beginUndoGroup("Ars: Remove Embedded Subtitles");
try{{
  var orig=null;
  if({target_idx}>=1 && {target_idx}<=c.numLayers){{
    var cand=c.layer({target_idx});
    if(cand && (!cand.source || cand.source.id==={item_id} || {item_id}===0)){{orig=cand;}}
  }}
  if(!orig && {item_id}>0){{
    for(var k=1;k<=c.numLayers;k++){{
      var l=c.layer(k);
      if(l.source && l.source.id==={item_id}){{orig=l;break;}}
    }}
  }}
  if(orig){{
    var fxParade=orig.property("ADBE Effect Parade");
    var fx=fxParade?fxParade.property({fx_match}):null;
    if(fx){{fx.remove();}}
  }}
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok("Removed embedded subtitles from layer."),
        Ok(msg) | Err(msg) => {
            log_line(&format!("remove_embedded_subtitles failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

/// Prepares sorted, non-overlapping `(start, duration, text)` marker cues for a single
/// marker-driven AE Text Layer (`ARS_SUB_MARKED`).
///
/// Using Layer Markers + a `Source Text` expression instead of `Source Text` keyframes guarantees:
/// 1. Changing font, color, weight, tracking, or size in AE's Character panel updates ALL cues at once.
/// 2. Silence gaps before the first cue, between cues, and after the last cue automatically render `""`.
/// 3. Dynamic `sourceRectAtTime` Anchor Point keeps every cue centered horizontally & vertically.
fn build_marker_sub_timeline(
    cues: &[SubCue],
    offset_secs: f64,
    clip_in_point: f64,
) -> (Vec<(f64, f64, String)>, f64, f64) {
    let mut sorted: Vec<(f64, f64, String)> = cues
        .iter()
        .filter_map(|c| {
            let txt = c.text.trim();
            if txt.is_empty() {
                return None;
            }
            let s = (c.start_secs + offset_secs).max(0.0);
            let e = (c.end_secs + offset_secs).max(s + 0.04);
            Some((s, e, txt.to_owned()))
        })
        .collect();
    if sorted.is_empty() {
        return (Vec::new(), 0.0, 0.0);
    }
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Merge cues starting at nearly the same timestamp (dual-speaker / overlapping lines).
    let mut merged: Vec<(f64, f64, String)> = Vec::with_capacity(sorted.len());
    for (s, e, txt) in sorted {
        if let Some(last) = merged.last_mut()
            && (s - last.0).abs() < 0.02
        {
            if !last.2.contains(&txt) {
                last.2.push('\n');
                last.2.push_str(&txt);
            }
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e, txt));
    }

    let first_start = merged[0].0;
    let layer_in = clip_in_point.max(0.0).min(first_start);
    let mut last_end = first_start + 0.04;
    let mut out: Vec<(f64, f64, String)> = Vec::with_capacity(merged.len());

    for i in 0..merged.len() {
        let (mut s, mut e, txt) = merged[i].clone();
        if let Some(prev) = out.last() {
            s = s.max(prev.0 + 0.001);
        }
        // Prevent a marker's duration from running past the next marker's start.
        if let Some(next) = merged.get(i + 1)
            && e > next.0
        {
            e = next.0.max(s + 0.04);
        }
        let dur = (e - s).max(0.04);
        last_end = last_end.max(s + dur);
        out.push((s, dur, txt));
    }

    (out, layer_in, last_end)
}

unsafe fn add_subtitles(
    suites: &AeSuites,
    cues: &[SubCue],
    font_size: f32,
    y_percent: f32,
    outline: f32,
    offset_secs: f64,
    clip_in_point: f64,
) -> AeFeedback {
    let (markers, layer_in, last_end) = build_marker_sub_timeline(cues, offset_secs, clip_in_point);
    if markers.is_empty() {
        return AeFeedback::err("No subtitle cues to add.");
    }
    let cue_count = markers.len();

    let mut markers_js = String::with_capacity(markers.len() * 48 + 2);
    markers_js.push('[');
    for (i, (start, dur, txt)) in markers.iter().enumerate() {
        if i > 0 {
            markers_js.push(',');
        }
        markers_js.push_str(&format!("[{start:.4},{dur:.4},{}]", js_str(txt)));
    }
    markers_js.push(']');

    let fs = font_size.clamp(12.0, 200.0);
    let yp = (y_percent / 100.0).clamp(0.1, 0.98);
    let ol = outline.clamp(0.0, 12.0);
    let src_expr = js_str(
        "var m=marker;var o=\"\";if(m.numKeys>0){var n=m.nearestKey(time).index;if(m.key(n).time>time)n--;if(n>=1){var k=m.key(n);var d=(k.duration&&k.duration>0)?k.duration:0.04;if(time>=k.time&&time<k.time+d){o=k.comment;}}}o;",
    );
    let anchor_expr = js_str(
        "try{var r=sourceRectAtTime(time,false);[r.left+r.width/2,r.top+r.height/2];}catch(e){value;}",
    );

    let js = format!(
        r#"(function(){{
var p=app.project;if(!p)return "No project";
var c=p.activeItem;if(!c||!(c instanceof CompItem))return "Open a composition first";
var list={markers_js};
function getTP(ly){{var g=ly.property("ADBE Text Properties");return (g&&g.property("ADBE Text Document"))||ly.property("Source Text");}}
function setPos(ly,x,y){{
  var tr=ly.property("ADBE Transform Group");
  var pos=tr?tr.property("ADBE Position"):ly.property("Position");
  if(!pos)return;
  if(pos.dimensionsSeparated && tr){{
    tr.property("ADBE Position_0").setValue(x);
    tr.property("ADBE Position_1").setValue(y);
  }}else if(ly.threeDLayer){{pos.setValue([x,y,0]);}}
  else{{pos.setValue([x,y]);}}
}}
app.beginUndoGroup("Ars: Add Subtitles");
try{{
  var prevSel=[];
  for(var s0=0;s0<c.selectedLayers.length;s0++){{
    var sl0=c.selectedLayers[s0];
    var sc0=sl0.comment||"";
    if(sc0!=="ARS_SUB_MARKED"&&sc0!=="ARS_SUB_KEYED"&&sc0!=="ARS_SUB"){{prevSel.push(sl0);}}
  }}
  for(var r=c.numLayers;r>=1;r--){{
    var cm=c.layer(r).comment||"";
    if(cm==="ARS_SUB_MARKED"||cm==="ARS_SUB_KEYED"||cm==="ARS_SUB"){{c.layer(r).remove();}}
  }}
  var ly=c.layers.addText("");
  ly.name="Ars Subtitles";
  ly.comment="ARS_SUB_MARKED";
  var tp=getTP(ly);
  var td=tp.value;
  try{{td.fontSize={fs:.1};}}catch(e){{}}
  try{{td.fillColor=[1,1,1];}}catch(e){{}}
  try{{td.applyFill=true;}}catch(e){{}}
  if({ol:.2}>0.05){{
    try{{td.applyStroke=true;}}catch(e){{}}
    try{{td.strokeColor=[0,0,0];}}catch(e){{}}
    try{{td.strokeWidth={ol:.1};}}catch(e){{}}
    try{{td.strokeOverFill=false;}}catch(e){{}}
  }}else{{
    try{{td.applyStroke=false;}}catch(e){{}}
  }}
  try{{td.justification=ParagraphJustification.CENTER_JUSTIFY;}}catch(e){{}}
  td.text="";
  tp.setValue(td);
  tp.expression={src_expr};
  var mk=ly.property("ADBE Marker");
  for(var i=0;i<list.length;i++){{
    var mv=new MarkerValue(list[i][2]);
    try{{mv.duration=list[i][1];}}catch(e){{}}
    mk.setValueAtTime(list[i][0],mv);
  }}
  var tr=ly.property("ADBE Transform Group");
  var ap=tr?tr.property("ADBE Anchor Point"):ly.property("Anchor Point");
  if(ap){{try{{ap.expression={anchor_expr};}}catch(e){{}}}}
  setPos(ly,c.width*0.5,c.height*{yp:.4});
  ly.inPoint={layer_in:.4};
  ly.outPoint=Math.max({layer_in:.4}+0.04,{last_end:.4});
  if(prevSel.length>0){{
    ly.selected=false;
    for(var s1=0;s1<prevSel.length;s1++){{try{{prevSel[s1].selected=true;}}catch(e){{}}}}
  }}
  try{{c.time=c.time;}}catch(e){{}}
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );

    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok(format!(
            "Applied Text layer ({cue_count} cues · styleable globally)."
        )),
        Ok(msg) | Err(msg) => {
            log_line(&format!("AddSubtitles error: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn update_subtitle_style(suites: &AeSuites, font_size: f32, y_percent: f32, outline: f32) {
    let fs = font_size.clamp(12.0, 200.0);
    let yp = (y_percent / 100.0).clamp(0.1, 0.98);
    let ol = outline.clamp(0.0, 12.0);
    let fx_match = js_str(crate::sub_fx::SUB_FX_MATCH_NAME);
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return;
function getTP(ly){{var g=ly.property("ADBE Text Properties");return (g&&g.property("ADBE Text Document"))||ly.property("Source Text");}}
function setPos(ly,x,y){{
  var tr=ly.property("ADBE Transform Group");
  var pos=tr?tr.property("ADBE Position"):ly.property("Position");
  if(!pos)return;
  if(pos.dimensionsSeparated && tr){{
    tr.property("ADBE Position_0").setValue(x);
    tr.property("ADBE Position_1").setValue(y);
  }}else if(ly.threeDLayer){{pos.setValue([x,y,0]);}}
  else{{pos.setValue([x,y]);}}
}}
function applyTD(td){{
  try{{td.fontSize={fs:.1};}}catch(e){{}}
  if({ol:.2}>0.05){{
    try{{td.applyStroke=true;td.strokeColor=[0,0,0];td.strokeWidth={ol:.1};td.strokeOverFill=false;}}catch(e){{}}
  }}else{{
    try{{td.applyStroke=false;}}catch(e){{}}
  }}
}}
var maxL=Math.min(c.numLayers,64);
for(var k=1;k<=maxL;k++){{
  var ly=c.layer(k);
  var cm=ly.comment||"";
  if(cm==="ARS_SUB_MARKED"){{
    try{{
      setPos(ly,c.width*0.5,c.height*{yp:.4});
      var tp=getTP(ly);
      var td=tp.value;
      applyTD(td);
      tp.setValue(td);
      try{{c.time=c.time;}}catch(e){{}}
    }}catch(e){{}}
    return;
  }}
  if(cm==="ARS_SUB_KEYED"){{
    try{{
      setPos(ly,c.width*0.5,c.height*{yp:.4});
      var tp2=getTP(ly);
      var nk=tp2.numKeys||0;
      for(var i=1;i<=nk;i++){{
        var td2=tp2.keyValue(i);
        applyTD(td2);
        tp2.setValueAtKey(i,td2);
      }}
      try{{c.time=c.time;}}catch(e){{}}
    }}catch(e){{}}
    return;
  }}
  try{{
    var fxP=ly.property("ADBE Effect Parade");
    var fx=fxP?fxP.property({fx_match}):null;
    if(fx){{
      fx.property(3).setValue({fs:.1});
      fx.property(4).setValue({y_percent:.1});
      fx.property(5).setValue({ol:.1});
      try{{c.time=c.time;}}catch(e){{}}
    }}
  }}catch(e){{}}
}}
}})();"#
    );
    let _ = unsafe { exec_script(suites, &js) };
}

unsafe fn update_subtitle_text(
    suites: &AeSuites,
    layer_index: i32,
    key_index: i32,
    new_text: &str,
) -> AeFeedback {
    let txt_js = js_str(new_text);
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
if({layer_index}<1||{layer_index}>c.numLayers)return "Layer missing";
app.beginUndoGroup("Ars: Edit Subtitle");
try{{
  var ly=c.layer({layer_index});
  if((ly.comment||"")==="ARS_SUB_MARKED" && {key_index}>0){{
    var mk=ly.property("ADBE Marker");
    if({key_index}<=mk.numKeys){{
      var mv=mk.keyValue({key_index});
      mv.comment={txt_js};
      mk.setValueAtKey({key_index},mv);
    }}
  }}else{{
    var tp=(ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text");
    if({key_index}>0 && {key_index}<=tp.numKeys){{
      var td=tp.keyValue({key_index});
      td.text={txt_js};
      tp.setValueAtKey({key_index},td);
    }}else{{
      var td2=tp.value;
      td2.text={txt_js};
      tp.setValue(td2);
    }}
  }}
  c.time=c.time;
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok("Subtitle updated."),
        Ok(msg) | Err(msg) => {
            log_line(&format!("update_subtitle_text failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn delete_subtitle(suites: &AeSuites, layer_index: i32, key_index: i32) -> AeFeedback {
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
if({layer_index}<1||{layer_index}>c.numLayers)return "Layer missing";
app.beginUndoGroup("Ars: Delete Subtitle");
try{{
  var ly=c.layer({layer_index});
  if((ly.comment||"")==="ARS_SUB_MARKED" && {key_index}>0){{
    var mk=ly.property("ADBE Marker");
    if({key_index}<=mk.numKeys){{mk.removeKey({key_index});}}
    if(mk.numKeys===0){{ly.remove();}}
  }}else if({key_index}>0){{
    var tp=(ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text");
    if({key_index}<=tp.numKeys){{
      if({key_index}<tp.numKeys && String(tp.keyValue({key_index}+1).text||"")===""){{
        tp.removeKey({key_index}+1);
      }}
      tp.removeKey({key_index});
    }}
    var anyNonEmpty=false;
    for(var i=1;i<=tp.numKeys;i++){{if(String(tp.keyValue(i).text||"")!==""){{anyNonEmpty=true;break;}}}}
    if(!anyNonEmpty){{ly.remove();}}
  }}else{{
    ly.remove();
  }}
  c.time=c.time;
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok("Deleted subtitle cue."),
        Ok(msg) | Err(msg) => {
            log_line(&format!("delete_subtitle failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn delete_all_subtitles(suites: &AeSuites) -> AeFeedback {
    const JS: &str = r#"(function(){
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
app.beginUndoGroup("Ars: Clear Subtitles");
var n=0;
try{
  for(var i=c.numLayers;i>=1;i--){
    var cm=c.layer(i).comment||"";
    if(cm==="ARS_SUB_MARKED"||cm==="ARS_SUB_KEYED"||cm==="ARS_SUB"){c.layer(i).remove();n++;}
  }
  c.time=c.time;
}catch(e){return e.toString();}finally{app.endUndoGroup();}
return "OK:"+n;
})();"#;
    match unsafe { exec_script(suites, JS) } {
        Ok(r) if r.starts_with("OK:") => AeFeedback::ok("Cleared subtitle text layer."),
        Ok(msg) | Err(msg) => {
            log_line(&format!("delete_all_subtitles failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn query_crop_focus(
    suites: &AeSuites,
    target_key: String,
    layer_index: Option<i32>,
    fallback_path: Option<PathBuf>,
    duration_secs: f64,
    src_w: u32,
    src_h: u32,
) -> AeFeedback {
    let seq = CROP_PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_png = std::env::temp_dir().join(format!("ars_crop_{}_{}.png", std::process::id(), seq));
    let tmp_png_js = js_str(&tmp_png.to_string_lossy());
    let fb_idx = layer_index.unwrap_or(0);

    let js = format!(
        r#"(function(){{
function esc(s){{return String(s||"").replace(/\\/g,"\\\\").replace(/\|/g,"\\|").replace(/\r/g,"").replace(/\n/g,"\\n").replace(/\t/g,"\\t");}}
function layerTime(ly,t){{
  try{{
    if(ly.timeRemapEnabled){{return ly.property("ADBE Time Remapping").valueAtTime(t,false);}}
  }}catch(e){{}}
  var st=(ly.stretch&&ly.stretch!==0)?(100.0/ly.stretch):1.0;
  return (t-ly.startTime)*st;
}}
function findNestedVid(comp,t,depth){{
  if(!comp||depth>3)return null;
  var n=Math.min(comp.numLayers,32);
  for(var pass=0;pass<2;pass++){{
    for(var k=1;k<=n;k++){{
      var cl=comp.layer(k);
      if(!cl||(pass===0&&!cl.enabled))continue;
      if(cl.source&&(cl.source instanceof FootageItem)&&cl.source.file){{
        return {{path:cl.source.file.fsName,dur:cl.source.duration||0,w:cl.source.width||cl.width||0,h:cl.source.height||cl.height||0,t:layerTime(cl,t)}};
      }}
      if(cl.source&&(cl.source instanceof CompItem)){{
        var r=findNestedVid(cl.source,layerTime(cl,t),depth+1);
        if(r)return r;
      }}
    }}
  }}
  return null;
}}
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "NONE";
var ly=null;
var rawSel=c.selectedLayers;
if(rawSel&&rawSel.length>0){{
  for(var i=0;i<rawSel.length;i++){{if(rawSel[i] instanceof AVLayer){{ly=rawSel[i];break;}}}}
}}
if(!ly&&{fb_idx}>=1&&{fb_idx}<=c.numLayers){{
  var cand=c.layer({fb_idx});
  if(cand instanceof AVLayer){{ly=cand;}}
}}
if(!ly)return "NONE";
var lt=layerTime(ly,c.time);
if(ly.source&&(ly.source instanceof CompItem)){{
  var ct=Math.max(0,Math.min(lt,Math.max(0,(ly.source.duration||0)-0.001)));
  try{{
    if(typeof ly.source.saveFrameToPng==="function"){{
      ly.source.saveFrameToPng(ct,new File({tmp_png_js}));
      return "PNG|"+(ly.source.width||ly.width||c.width)+"|"+(ly.source.height||ly.height||c.height);
    }}
  }}catch(e){{}}
  var nv=findNestedVid(ly.source,ct,0);
  if(nv){{return "VID|"+esc(nv.path)+"|"+nv.dur+"|"+nv.w+"|"+nv.h+"|"+nv.t;}}
  return "NONE";
}}
if(ly.source&&(ly.source instanceof FootageItem)&&ly.source.file){{
  var dur=ly.source.duration||0;
  var w=ly.source.width||ly.width||0;
  var h=ly.source.height||ly.height||0;
  return "VID|"+esc(ly.source.file.fsName)+"|"+dur+"|"+w+"|"+h+"|"+lt;
}}
try{{
  if(typeof c.saveFrameToPng==="function"){{
    c.saveFrameToPng(c.time,new File({tmp_png_js}));
    return "PNG|"+c.width+"|"+c.height;
  }}
}}catch(e){{}}
return "NONE";
}})();"#
    );

    if let Ok(raw) = unsafe { exec_script(suites, &js) } {
        let parts: Vec<&str> = raw.split('|').collect();
        match parts.first().copied() {
            Some("PNG") if parts.len() >= 3 => {
                if tmp_png.metadata().is_ok_and(|m| m.len() > 0) {
                    let w = parts[1].parse::<u32>().unwrap_or(src_w).max(2);
                    let h = parts[2].parse::<u32>().unwrap_or(src_h).max(2);
                    return AeFeedback {
                        message: String::new(),
                        is_error: false,
                        active_audio: None,
                        crop_focus: Some(CropFocusPayload::CompFrame {
                            target_key,
                            png_path: tmp_png,
                            src_w: w,
                            src_h: h,
                        }),
                    };
                }
            }
            Some("VID") if parts.len() >= 6 => {
                let _ = std::fs::remove_file(&tmp_png);
                let path = PathBuf::from(unescape_field(parts[1]));
                let dur = parts[2]
                    .parse::<f64>()
                    .ok()
                    .filter(|d| d.is_finite() && *d > 0.05)
                    .unwrap_or(duration_secs);
                let w = parts[3]
                    .parse::<u32>()
                    .ok()
                    .filter(|&v| v >= 16)
                    .unwrap_or(src_w);
                let h = parts[4]
                    .parse::<u32>()
                    .ok()
                    .filter(|&v| v >= 16)
                    .unwrap_or(src_h);
                let t = parts[5].parse::<f64>().ok().filter(|v| v.is_finite());
                if path.is_file() {
                    return AeFeedback {
                        message: String::new(),
                        is_error: false,
                        active_audio: None,
                        crop_focus: Some(CropFocusPayload::VideoFile {
                            target_key,
                            path,
                            duration_secs: dur,
                            src_w: w,
                            src_h: h,
                            focus_secs: t,
                        }),
                    };
                }
            }
            _ => {}
        }
    }
    let _ = std::fs::remove_file(&tmp_png);
    if let Some(path) = fallback_path.filter(|p| p.is_file()) {
        return AeFeedback {
            message: String::new(),
            is_error: false,
            active_audio: None,
            crop_focus: Some(CropFocusPayload::VideoFile {
                target_key,
                path,
                duration_secs,
                src_w,
                src_h,
                focus_secs: None,
            }),
        };
    }
    AeFeedback::err("Cannot auto-detect black bars on this layer.")
}

unsafe fn apply_crop(
    suites: &AeSuites,
    crop: CropBox,
    mode: CropMode,
    resize_comp: bool,
    fallback_layer_index: Option<i32>,
) -> AeFeedback {
    let x = crop.x as f64;
    let y = crop.y as f64;
    let w = crop.w as f64;
    let h = crop.h as f64;
    let src_w = crop.src_w.max(2) as f64;
    let src_h = crop.src_h.max(2) as f64;
    let mode_int = match mode {
        CropMode::Fill => 1,
        CropMode::Fit => 2,
        CropMode::Exact => 0,
    };
    let do_resize = if resize_comp || mode == CropMode::Exact {
        1
    } else {
        0
    };
    let fb_idx = fallback_layer_index.unwrap_or(0);

    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "Open a composition first";
var sl=[];
var rawSel=c.selectedLayers;
if(rawSel && rawSel.length>0){{for(var q=0;q<rawSel.length;q++)sl.push(rawSel[q]);}}
else if({fb_idx}>=1 && {fb_idx}<=c.numLayers){{sl.push(c.layer({fb_idx}));}}
if(sl.length===0)return "Select a video or composition layer first";
function setProp(prop,val){{if(!prop)return;if(prop.numKeys>0){{prop.setValueAtTime(c.time,val);}}else{{prop.setValue(val);}}}}
app.beginUndoGroup("Ars: Remove Black Bars");
var applied=0;
try{{
  var x={x:.2},y={y:.2},w={w:.2},h={h:.2};
  var srcW={src_w:.2},srcH={src_h:.2};
  if({do_resize}===1){{
    c.width=Math.max(4,Math.round(w));
    c.height=Math.max(4,Math.round(h));
  }}
  var cw=c.width,ch=c.height;
  for(var i=0;i<sl.length;i++){{
    var ly=sl[i];
    if(!(ly instanceof AVLayer)||ly.locked||ly.nullLayer)continue;
    var lw=(ly.width&&ly.width>0)?ly.width:((ly.source&&ly.source.width)?ly.source.width:srcW);
    var lh=(ly.height&&ly.height>0)?ly.height:((ly.source&&ly.source.height)?ly.source.height:srcH);
    var rx=lw/srcW,ry=lh/srcH;
    var lx=x*rx,ly0=y*ry,lw2=Math.max(2,w*rx),lh2=Math.max(2,h*ry);
    var masks=ly.property("ADBE Mask Parade");
    if(masks){{
      var m=null;
      for(var k=1;k<=masks.numProperties;k++){{
        if(masks.property(k).name==="Ars Crop"){{m=masks.property(k);break;}}
      }}
      if(!m){{m=masks.addProperty("ADBE Mask Atom");m.name="Ars Crop";}}
      m.maskMode=MaskMode.ADD;
      var sh=new Shape();
      sh.vertices=[[lx,ly0],[lx+lw2,ly0],[lx+lw2,ly0+lh2],[lx,ly0+lh2]];
      sh.closed=true;
      setProp(m.property("ADBE Mask Shape"),sh);
    }}
    var tr=ly.property("ADBE Transform Group");
    var ap=tr?tr.property("ADBE Anchor Point"):ly.property("Anchor Point");
    var pos=tr?tr.property("ADBE Position"):ly.property("Position");
    var sc=tr?tr.property("ADBE Scale"):ly.property("Scale");
    if(ly.threeDLayer){{
      setProp(ap,[lx+lw2*0.5,ly0+lh2*0.5,0]);
    }}else{{
      setProp(ap,[lx+lw2*0.5,ly0+lh2*0.5]);
    }}
    if(pos && pos.dimensionsSeparated && tr){{
      setProp(tr.property("ADBE Position_0"),cw*0.5);
      setProp(tr.property("ADBE Position_1"),ch*0.5);
    }}else if(ly.threeDLayer){{
      setProp(pos,[cw*0.5,ch*0.5,0]);
    }}else{{
      setProp(pos,[cw*0.5,ch*0.5]);
    }}
    var sx=100.0,sy=100.0;
    if({mode_int}===1){{
      sx=(cw/lw2)*100.0;
      sy=(ch/lh2)*100.0;
    }}else if({mode_int}===2 && {do_resize}===0){{
      var s=Math.min(cw/lw2,ch/lh2)*100.0;
      sx=s;sy=s;
    }}
    if(ly.threeDLayer){{setProp(sc,[sx,sy,100]);}}
    else{{setProp(sc,[sx,sy]);}}
    applied++;
  }}
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
if(applied===0)return "Select an unlocked video or composition layer first";
return "OK:"+applied;
}})();"#
    );

    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r.starts_with("OK:") => {
            let label = match mode {
                CropMode::Fill => "Fill",
                CropMode::Fit => "Fit",
                CropMode::Exact => "Crop Comp",
            };
            AeFeedback::ok(format!("Applied {label} ({}×{}).", crop.w, crop.h))
        }
        Ok(msg) | Err(msg) => {
            log_line(&format!("apply_crop failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn reset_crop(suites: &AeSuites, fallback_layer_index: Option<i32>) -> AeFeedback {
    let fb_idx = fallback_layer_index.unwrap_or(0);
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
var sl=[];
var rawSel=c.selectedLayers;
if(rawSel && rawSel.length>0){{for(var q=0;q<rawSel.length;q++)sl.push(rawSel[q]);}}
else if({fb_idx}>=1 && {fb_idx}<=c.numLayers){{sl.push(c.layer({fb_idx}));}}
if(sl.length===0)return "Select a layer first";
function setProp(prop,val){{if(!prop)return;if(prop.numKeys>0){{prop.setValueAtTime(c.time,val);}}else{{prop.setValue(val);}}}}
app.beginUndoGroup("Ars: Reset Crop");
try{{
  for(var i=0;i<sl.length;i++){{
    var ly=sl[i];
    if(!(ly instanceof AVLayer)||ly.locked||ly.nullLayer)continue;
    var masks=ly.property("ADBE Mask Parade");
    if(masks){{
      for(var k=masks.numProperties;k>=1;k--){{
        if(masks.property(k).name==="Ars Crop"){{masks.property(k).remove();}}
      }}
    }}
    var lw=(ly.width&&ly.width>0)?ly.width:((ly.source&&ly.source.width)?ly.source.width:c.width);
    var lh=(ly.height&&ly.height>0)?ly.height:((ly.source&&ly.source.height)?ly.source.height:c.height);
    var tr=ly.property("ADBE Transform Group");
    var ap=tr?tr.property("ADBE Anchor Point"):ly.property("Anchor Point");
    var pos=tr?tr.property("ADBE Position"):ly.property("Position");
    var sc=tr?tr.property("ADBE Scale"):ly.property("Scale");
    if(ly.threeDLayer){{
      setProp(ap,[lw*0.5,lh*0.5,0]);
      setProp(sc,[100,100,100]);
    }}else{{
      setProp(ap,[lw*0.5,lh*0.5]);
      setProp(sc,[100,100]);
    }}
    if(pos && pos.dimensionsSeparated && tr){{
      setProp(tr.property("ADBE Position_0"),c.width*0.5);
      setProp(tr.property("ADBE Position_1"),c.height*0.5);
    }}else if(ly.threeDLayer){{
      setProp(pos,[c.width*0.5,c.height*0.5,0]);
    }}else{{
      setProp(pos,[c.width*0.5,c.height*0.5]);
    }}
  }}
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok("Reset crop on layer(s)."),
        Ok(msg) | Err(msg) => {
            log_line(&format!("reset_crop failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_sub_timeline_merges_overlaps_and_caps_durations() {
        let cues = vec![
            SubCue {
                start_secs: 1.0,
                end_secs: 2.5,
                text: "First line".into(),
            },
            SubCue {
                start_secs: 1.01,
                end_secs: 2.6,
                text: "Second speaker".into(),
            },
            SubCue {
                start_secs: 4.0,
                end_secs: 5.5,
                text: "Last line".into(),
            },
        ];
        let (markers, layer_in, last_end) = build_marker_sub_timeline(&cues, 0.0, 0.0);
        assert!((layer_in - 0.0).abs() < 1e-4);
        assert!((last_end - 5.5).abs() < 1e-4);
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].2, "First line\nSecond speaker");
        assert!((markers[0].0 - 1.0).abs() < 1e-4);
        assert!((markers[0].1 - 1.6).abs() < 1e-4);
        assert_eq!(markers[1].2, "Last line");
        assert!((markers[1].0 - 4.0).abs() < 1e-4);
        assert!((markers[1].1 - 1.5).abs() < 1e-4);
    }

    #[test]
    fn clip_cues_to_layer_filters_and_shifts_cut_middle_segment() {
        let cues = vec![
            SubCue {
                start_secs: 10.0,
                end_secs: 12.0,
                text: "Opening".into(),
            },
            SubCue {
                start_secs: 771.3,
                end_secs: 773.8,
                text: "Cut line 1".into(),
            },
            SubCue {
                start_secs: 774.2,
                end_secs: 777.0,
                text: "Cut line 2".into(),
            },
            SubCue {
                start_secs: 900.0,
                end_secs: 905.0,
                text: "Ending".into(),
            },
        ];
        // Episode cut at 771.0s..775.8s and slid to comp 0.0s..4.8s (`startTime = -771.0`)
        let clipped = clip_cues_to_layer(&cues, -771.0, 0.0, 4.8, 100.0);
        assert_eq!(clipped.len(), 2);
        assert_eq!(clipped[0].text, "Cut line 1");
        assert!((clipped[0].start_secs - 0.3).abs() < 1e-4);
        assert!((clipped[0].end_secs - 2.8).abs() < 1e-4);
        assert_eq!(clipped[1].text, "Cut line 2");
        assert!((clipped[1].start_secs - 3.2).abs() < 1e-4);
        assert!((clipped[1].end_secs - 4.8).abs() < 1e-4);
    }

    #[test]
    fn unescape_preserves_windows_paths_with_n_r_t_and_pipes() {
        // Simulate JS esc() output for `D:\renders\new_clip\temp_01.mkv`
        let escaped_path = r"D:\\renders\\new_clip\\temp_01.mkv";
        assert_eq!(
            unescape_field(escaped_path),
            r"D:\renders\new_clip\temp_01.mkv"
        );

        // Simulate multiline subtitle with pipe character
        let escaped_sub = r"Line 1 \| intro\nLine 2\twith tab";
        assert_eq!(
            unescape_field(escaped_sub),
            "Line 1 | intro\nLine 2\twith tab"
        );
    }

    #[test]
    fn js_str_escapes_unicode_and_quotes_safely() {
        let s = js_str("Hello \"Ars\"\n日本語");
        assert_eq!(s, "\"Hello \\\"Ars\\\"\\n\\u65e5\\u672c\\u8a9e\"");
    }
}
