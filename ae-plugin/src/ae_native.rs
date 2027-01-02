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
    /// Native AE `TextDocument.fontSize` for this cue (`0.0` when unavailable).
    pub font_size: f32,
    /// Native AE `TextDocument.font` PostScript name (empty when unavailable).
    pub font: String,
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
        font: String,
        font_size: f32,
        y_percent: f32,
        outline: f32,
        wrap_chars: u32,
        offset_secs: f64,
        clip_in_point: f64,
    },
    UpdateSubtitleFont {
        font: String,
    },
    SyncSubtitleFontFromPlayhead,
    UpdateSubtitleStyle {
        font_size: f32,
        y_percent: f32,
        outline: f32,
        wrap_chars: u32,
        update_size: bool,
        update_y: bool,
        update_outline: bool,
        update_wrap: bool,
    },
    UpdateSubtitleText {
        layer_index: i32,
        key_index: i32,
        new_text: String,
    },
    UpdateSubtitleTexts {
        edits: Vec<(i32, i32, String)>,
    },
    UpdateSubtitleCueSize {
        layer_index: i32,
        key_index: i32,
        font_size: f32,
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
        let action = if let AeAction::UpdateSubtitleStyle {
            font_size,
            y_percent,
            outline,
            wrap_chars,
            mut update_size,
            mut update_y,
            mut update_outline,
            mut update_wrap,
        } = action
        {
            q.retain(|a| {
                if let AeAction::UpdateSubtitleStyle {
                    update_size: prev_s,
                    update_y: prev_y,
                    update_outline: prev_o,
                    update_wrap: prev_w,
                    ..
                } = a
                {
                    update_size |= *prev_s;
                    update_y |= *prev_y;
                    update_outline |= *prev_o;
                    update_wrap |= *prev_w;
                    false
                } else {
                    true
                }
            });
            AeAction::UpdateSubtitleStyle {
                font_size,
                y_percent,
                outline,
                wrap_chars,
                update_size,
                update_y,
                update_outline,
                update_wrap,
            }
        } else if let AeAction::UpdateSubtitleCueSize {
            layer_index,
            key_index,
            ..
        } = action
        {
            q.retain(|a| {
                !matches!(
                    a,
                    AeAction::UpdateSubtitleCueSize {
                        layer_index: li,
                        key_index: ki,
                        ..
                    } if *li == layer_index && *ki == key_index
                )
            });
            action
        } else {
            action
        };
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
function esc(s){return String(s||"").replace(/\\/g,"\\\\").replace(/\|/g,"\\|").replace(/\r\n/g,"\n").replace(/\r/g,"\n").replace(/\n/g,"\\n").replace(/\t/g,"\\t");}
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
        if(sfx){
          out.push("E|"+fiid);
          if(ffp!==""){
            try{
              var localM=function(l){
                var tr=l.property("ADBE Transform Group");
                var a=tr.property("ADBE Anchor Point").value;
                var p=tr.property("ADBE Position");
                var pv=(p.dimensionsSeparated)?[tr.property("ADBE Position_0").value,tr.property("ADBE Position_1").value]:p.value;
                var sc=tr.property("ADBE Scale").value;
                var r=0;try{var rp=tr.property("ADBE Rotate Z")||tr.property("ADBE Rotation");if(rp)r=rp.value*Math.PI/180;}catch(e){}
                var sx=(sc[0]||100)/100,sy=(sc[1]||100)/100;
                var cs=Math.cos(r),sn=Math.sin(r);
                var m00=cs*sx,m01=-sn*sy,m10=sn*sx,m11=cs*sy;
                return [m00,m01,pv[0]-(m00*a[0]+m01*a[1]),m10,m11,pv[1]-(m10*a[0]+m11*a[1])];
              };
              var mulM=function(B,A){return [B[0]*A[0]+B[1]*A[3],B[0]*A[1]+B[1]*A[4],B[0]*A[2]+B[1]*A[5]+B[2],B[3]*A[0]+B[4]*A[3],B[3]*A[1]+B[4]*A[4],B[3]*A[2]+B[4]*A[5]+B[5]];};
              var M=localM(ly),par=ly.parent,g0=0;
              while(par&&g0++<16){M=mulM(localM(par),M);par=par.parent;}
              var det=M[0]*M[4]-M[1]*M[3];
              if(Math.abs(det)>1e-6){
                var i00=M[4]/det,i01=-M[1]/det,i10=-M[3]/det,i11=M[0]/det;
                var itx=-(i00*M[2]+i01*M[5]),ity=-(i10*M[2]+i11*M[5]);
                var msx=Math.sqrt(M[0]*M[0]+M[3]*M[3]),msy=Math.sqrt(M[1]*M[1]+M[4]*M[4]);
                out.push("X|"+esc(ffp)+"|"+c.width+"|"+c.height+"|"+i00+"|"+i01+"|"+itx+"|"+i10+"|"+i11+"|"+ity+"|"+msx+"|"+msy);
              }
            }catch(e){}
          }
        }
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
function esc(s){return String(s||"").replace(/\\/g,"\\\\").replace(/\|/g,"\\|").replace(/\r\n/g,"\n").replace(/\r/g,"\n").replace(/\n/g,"\\n").replace(/\t/g,"\\t");}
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
      var tpM=(ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text");
      var fsM=0;var fnM="";try{var dvM=tpM.value;fsM=dvM.fontSize||0;fnM=String(dvM.font||"");}catch(e){}
      var nk=mk.numKeys||0;
      for(var i=1;i<=nk;i++){
        var mv=mk.keyValue(i);
        var txt=String(mv.comment||"");
        if(txt==="")continue;
        var t0=mk.keyTime(i);
        var t1=t0+Math.max(0.04,mv.duration||0);
        var fsCue=parseFloat(mv.chapter)||fsM;
        out.push("S|"+ly.index+"|"+i+"|"+esc(ly.name)+"|"+esc(txt)+"|"+t0+"|"+t1+"|"+fsCue+"|"+esc(fnM));
      }
    }catch(e){}
    return out.join("\n");
  }
  if(cm==="ARS_SUB_KEYED"){
    try{
      var tp=(ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text");
      var nk2=tp.numKeys||0;
      for(var j2=1;j2<=nk2;j2++){
        var kv2=tp.keyValue(j2);
        var txt2=String(kv2.text||"");
        if(txt2==="")continue;
        var fs2=0;var fn2="";try{fs2=kv2.fontSize||0;fn2=String(kv2.font||"");}catch(e){}
        var s0=tp.keyTime(j2);
        var s1=(j2<nk2)?tp.keyTime(j2+1):ly.outPoint;
        out.push("S|"+ly.index+"|"+j2+"|"+esc(ly.name)+"|"+esc(txt2)+"|"+s0+"|"+s1+"|"+fs2+"|"+esc(fn2));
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
    var fsL=0;var fnL="";
    try{var tpL=(l2.property("ADBE Text Properties")&&l2.property("ADBE Text Properties").property("ADBE Text Document"))||l2.property("Source Text");var dvL=tpL.value;t2=dvL.text;fsL=dvL.fontSize||0;fnL=String(dvL.font||"");}catch(e){}
    out.push("S|"+l2.index+"|0|"+esc(l2.name)+"|"+esc(t2)+"|"+l2.inPoint+"|"+l2.outPoint+"|"+fsL+"|"+esc(fnL));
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
                font_size: parts
                    .get(7)
                    .and_then(|v| v.parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(0.0),
                font: parts.get(8).map(|s| unescape_field(s)).unwrap_or_default(),
            });
        }
    }
    subs
}

fn parse_layer_xform(p: &[&str]) -> Option<crate::sub_fx::LayerCompXform> {
    if p.len() < 10 {
        return None;
    }
    Some(crate::sub_fx::LayerCompXform {
        comp_w: p[0].parse().ok()?,
        comp_h: p[1].parse().ok()?,
        i00: p[2].parse().ok()?,
        i01: p[3].parse().ok()?,
        itx: p[4].parse().ok()?,
        i10: p[5].parse().ok()?,
        i11: p[6].parse().ok()?,
        ity: p[7].parse().ok()?,
        sx: p[8].parse().ok()?,
        sy: p[9].parse().ok()?,
    })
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
            Some("X") if parts.len() >= 12 => {
                let fp = unescape_field(parts[1]);
                if !fp.is_empty()
                    && let Some(xf) = parse_layer_xform(&parts[2..])
                {
                    crate::sub_fx::set_layer_comp_xform(Path::new(&fp), xf);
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
            font,
            font_size,
            y_percent,
            outline,
            wrap_chars,
            offset_secs,
            clip_in_point,
        } => Some(unsafe {
            add_subtitles(
                suites,
                &cues,
                &font,
                SubtitleStyle {
                    font_size,
                    y_percent,
                    outline,
                    wrap_chars,
                },
                offset_secs,
                clip_in_point,
            )
        }),
        AeAction::UpdateSubtitleFont { font } => {
            Some(unsafe { update_subtitle_font(suites, &font) })
        }
        AeAction::SyncSubtitleFontFromPlayhead => {
            Some(unsafe { sync_subtitle_font_from_playhead(suites) })
        }
        AeAction::UpdateSubtitleStyle {
            font_size,
            y_percent,
            outline,
            wrap_chars,
            update_size,
            update_y,
            update_outline,
            update_wrap,
        } => {
            unsafe {
                update_subtitle_style(
                    suites,
                    SubtitleStyle {
                        font_size,
                        y_percent,
                        outline,
                        wrap_chars,
                    },
                    (update_size, update_y, update_outline, update_wrap),
                )
            };
            None
        }
        AeAction::UpdateSubtitleText {
            layer_index,
            key_index,
            new_text,
        } => Some(unsafe { update_subtitle_text(suites, layer_index, key_index, &new_text) }),
        AeAction::UpdateSubtitleTexts { edits } => {
            Some(unsafe { update_subtitle_texts(suites, &edits) })
        }
        AeAction::UpdateSubtitleCueSize {
            layer_index,
            key_index,
            font_size,
        } => Some(unsafe { update_subtitle_cue_size(suites, layer_index, key_index, font_size) }),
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
  try{{
    var localM=function(l){{
      var tr=l.property("ADBE Transform Group");
      var a=tr.property("ADBE Anchor Point").value;
      var p=tr.property("ADBE Position");
      var pv=(p.dimensionsSeparated)?[tr.property("ADBE Position_0").value,tr.property("ADBE Position_1").value]:p.value;
      var sc=tr.property("ADBE Scale").value;
      var r=0;try{{var rp=tr.property("ADBE Rotate Z")||tr.property("ADBE Rotation");if(rp)r=rp.value*Math.PI/180;}}catch(e){{}}
      var sx=(sc[0]||100)/100,sy=(sc[1]||100)/100;
      var cs=Math.cos(r),sn=Math.sin(r);
      var m00=cs*sx,m01=-sn*sy,m10=sn*sx,m11=cs*sy;
      return [m00,m01,pv[0]-(m00*a[0]+m01*a[1]),m10,m11,pv[1]-(m10*a[0]+m11*a[1])];
    }};
    var mulM=function(B,A){{return [B[0]*A[0]+B[1]*A[3],B[0]*A[1]+B[1]*A[4],B[0]*A[2]+B[1]*A[5]+B[2],B[3]*A[0]+B[4]*A[3],B[3]*A[1]+B[4]*A[4],B[3]*A[2]+B[4]*A[5]+B[5]];}};
    var M=localM(orig),par=orig.parent,g0=0;
    while(par&&g0++<16){{M=mulM(localM(par),M);par=par.parent;}}
    var det=M[0]*M[4]-M[1]*M[3];
    if(Math.abs(det)>1e-6){{
      var i00=M[4]/det,i01=-M[1]/det,i10=-M[3]/det,i11=M[0]/det;
      var itx=-(i00*M[2]+i01*M[5]),ity=-(i10*M[2]+i11*M[5]);
      var msx=Math.sqrt(M[0]*M[0]+M[3]*M[3]),msy=Math.sqrt(M[1]*M[1]+M[4]*M[4]);
      fx.enabled=false;
      fx.enabled=true;
      return "OK|"+c.width+"|"+c.height+"|"+i00+"|"+i01+"|"+itx+"|"+i10+"|"+i11+"|"+ity+"|"+msx+"|"+msy;
    }}
  }}catch(e){{}}
  fx.enabled=false;
  fx.enabled=true;
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );

    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" || r.starts_with("OK|") => {
            if let Some(rest) = r.strip_prefix("OK|") {
                let p: Vec<&str> = rest.split('|').collect();
                if let Some(xf) = parse_layer_xform(&p) {
                    crate::sub_fx::set_layer_comp_xform(source_path, xf);
                }
            }
            AeFeedback::ok("Subtitles active in Effect Controls (no layers).")
        }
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
/// 3. Pure-math `style.fontSize` Anchor Point (no `sourceRectAtTime` cache races) plus matching
///    static fallback keeps every cue centered horizontally & vertically without mid-cue jumps.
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

/// Sets a live, ES3-safe `sourceRectAtTime(time, false)` Anchor Point expression on subtitle
/// Text layers (`ARS_SUB_KEYED` / `ARS_SUB_MARKED`) with a centered static fallback value.
///
/// Keeps every 1-line, 2-line, and 3-line cue dead-centered horizontally and vertically —
/// automatically adapting whenever the user changes Font, Size, Leading (vertical spacing),
/// or edits text in AE's Character panel, with zero frame-rounding misses.
const JS_BAKE_ANCHOR_KEYS: &str = r#"function bakeAnchorKeys(ly,fallbackFs){
  var tr=ly.property("ADBE Transform Group");
  var ap=tr?tr.property("ADBE Anchor Point"):ly.property("Anchor Point");
  if(!ap||ly.locked)return;
  while(ap.numKeys>0){try{ap.removeKey(1);}catch(e){break;}}
  var is3d=!!ly.threeDLayer;
  var fbY=-(fallbackFs||48)*0.36;
  try{ap.setValue(is3d?[0,fbY,0]:[0,fbY]);}catch(e){}
  try{
    ap.expression='try{var r=sourceRectAtTime(time,false);if(r.width>0&&r.height>0){var ax=r.left+r.width*0.5;var ay=r.top+r.height*0.5;(value.length>2)?[ax,ay,value[2]]:[ax,ay];}else{value;}}catch(e){value;}';
    ap.expressionEnabled=true;
  }catch(e){}
}"#;

/// Approximate display column width (`2` for wide CJK/Hangul/fullwidth glyphs, `1` otherwise).
fn char_display_cols(c: char) -> usize {
    match c {
        '\u{1100}'..='\u{115F}'
        | '\u{2E80}'..='\u{A4CF}'
        | '\u{AC00}'..='\u{D7A3}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FF60}'
        | '\u{FFE0}'..='\u{FFE6}' => 2,
        _ => 1,
    }
}

pub(crate) fn display_cols(s: &str) -> usize {
    s.chars().map(char_display_cols).sum()
}

fn ends_clause_punct(s: &str) -> bool {
    matches!(
        s.chars().last(),
        Some(
            ',' | ';' | ':' | '—' | '-' | '.' | '?' | '!' | '…' | '、' | '。' | '，' | '！' | '？'
        )
    )
}

fn wrap_single_line(line: &str, max_cols: usize) -> Vec<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let total = display_cols(trimmed);
    if max_cols == 0 || total <= max_cols {
        return vec![trimmed.to_owned()];
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() <= 1 {
        // Spaceless CJK / single very long token: split near balanced column widths.
        let n_lines = total.div_ceil(max_cols).max(2);
        let target = total.div_ceil(n_lines);
        let mut out = Vec::with_capacity(n_lines);
        let mut cur = String::new();
        let mut cur_cols = 0usize;
        for ch in trimmed.chars() {
            let w = char_display_cols(ch);
            if !cur.is_empty()
                && (cur_cols + w > max_cols
                    || (out.len() + 1 < n_lines && cur_cols >= target && ends_clause_punct(&cur)))
            {
                out.push(cur);
                cur = String::new();
                cur_cols = 0;
            }
            cur.push(ch);
            cur_cols += w;
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        return out;
    }

    let word_cols: Vec<usize> = words.iter().map(|w| display_cols(w)).collect();
    let n_lines = total.div_ceil(max_cols).max(2);
    if n_lines == 2 {
        // Netflix/BBC balanced 2-line split, preferring natural punctuation pauses near center.
        let mut best_idx = 1usize;
        let mut best_score = i64::MAX;
        let mut left_cols = 0usize;
        for i in 1..words.len() {
            left_cols += word_cols[i - 1] + usize::from(i > 1);
            let right_cols = total.saturating_sub(left_cols + 1);
            let overflow = left_cols.saturating_sub(max_cols) + right_cols.saturating_sub(max_cols);
            let mut score = (left_cols as i64 - right_cols as i64).abs() + overflow as i64 * 100;
            if ends_clause_punct(words[i - 1]) {
                score -= 6;
            }
            if score < best_score {
                best_score = score;
                best_idx = i;
            }
        }
        return vec![words[..best_idx].join(" "), words[best_idx..].join(" ")];
    }

    // 3+ lines: balanced greedy fill toward `total / n_lines` while never exceeding `max_cols`.
    let mut out = Vec::with_capacity(n_lines);
    let mut start = 0usize;
    let mut rem_cols = total;
    while start < words.len() {
        let rem_lines = n_lines.saturating_sub(out.len()).max(1);
        let target = rem_cols.div_ceil(rem_lines).min(max_cols);
        let mut end = start + 1;
        let mut cur_cols = word_cols[start];
        let mut punct_end: Option<(usize, usize)> = None;
        while end < words.len() {
            let next_cols = cur_cols + 1 + word_cols[end];
            if next_cols > max_cols {
                break;
            }
            if cur_cols >= target && rem_lines > 1 {
                let over = next_cols.saturating_sub(target);
                let under = target.saturating_sub(cur_cols);
                if under <= over {
                    break;
                }
            }
            if ends_clause_punct(words[end - 1]) && cur_cols + 4 >= target {
                punct_end = Some((end, cur_cols));
            }
            cur_cols = next_cols;
            end += 1;
        }
        if rem_lines > 1
            && let Some((pi, pcols)) = punct_end
            && pi > start
        {
            end = pi;
            cur_cols = pcols;
        }
        out.push(words[start..end].join(" "));
        rem_cols = rem_cols.saturating_sub(cur_cols + 1);
        start = end;
    }
    out
}

/// Wraps subtitle text into balanced lines of at most `max_chars` visual columns (`0` = no wrap).
pub(crate) fn wrap_subtitle_text(text: &str, max_chars: u32) -> String {
    let max_cols = max_chars as usize;
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if max_cols == 0 {
        return normalized
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }
    let mut out = Vec::new();
    for para in normalized.lines() {
        out.extend(wrap_single_line(para, max_cols));
    }
    out.join("\n")
}

/// Converts merged subtitle cues into `(time, text)` Hold Keyframes for a single native
/// `ARS_SUB_KEYED` AE Text Layer (zero `Source Text` expression).
///
/// Explicit empty `""` keyframes close every gap and follow the final cue so silence never shows
/// stale text, while keeping every cue directly double-clickable and customizable per word
/// (per-word colors, bold/italic, wording) with AE's Type Tool.
fn build_keyed_sub_timeline(
    cues: &[SubCue],
    offset_secs: f64,
    clip_in_point: f64,
) -> (Vec<(f64, String)>, usize, f64, f64) {
    let (markers, _clip_in, last_end) = build_marker_sub_timeline(cues, offset_secs, clip_in_point);
    if markers.is_empty() {
        return (Vec::new(), 0, 0.0, 0.0);
    }
    let layer_in = markers[0].0.max(clip_in_point.max(0.0));
    let cue_count = markers.len();
    let mut keys = Vec::with_capacity(cue_count * 2);
    for (i, (start, dur, text)) in markers.iter().enumerate() {
        keys.push((*start, text.clone()));
        let end = *start + *dur;
        let next_start = markers.get(i + 1).map(|m| m.0);
        if next_start.is_none_or(|ns| ns > end + 0.001) {
            keys.push((end, String::new()));
        }
    }
    (keys, cue_count, layer_in, last_end)
}

#[derive(Clone, Copy)]
struct SubtitleStyle {
    font_size: f32,
    y_percent: f32,
    outline: f32,
    wrap_chars: u32,
}

unsafe fn add_subtitles(
    suites: &AeSuites,
    cues: &[SubCue],
    font_ps: &str,
    style: SubtitleStyle,
    offset_secs: f64,
    clip_in_point: f64,
) -> AeFeedback {
    let SubtitleStyle {
        font_size,
        y_percent,
        outline,
        wrap_chars,
    } = style;
    let (keys, cue_count, layer_in, last_end) =
        build_keyed_sub_timeline(cues, offset_secs, clip_in_point);
    if keys.is_empty() {
        return AeFeedback::err("No subtitle cues to add.");
    }

    let mut keys_js = String::with_capacity(keys.len() * 48 + 2);
    keys_js.push('[');
    for (i, (t, txt)) in keys.iter().enumerate() {
        if i > 0 {
            keys_js.push(',');
        }
        let wrapped = if txt.is_empty() || wrap_chars == 0 {
            txt.clone()
        } else {
            wrap_subtitle_text(txt, wrap_chars)
        };
        keys_js.push_str(&format!("[{t:.4},{}]", js_str(&wrapped)));
    }
    keys_js.push(']');

    let fs = font_size.clamp(12.0, 200.0);
    let yp = (y_percent / 100.0).clamp(0.1, 0.98);
    let ol = outline.clamp(0.0, 12.0);
    let req_font_js = js_str(font_ps.trim());
    let bake_js = JS_BAKE_ANCHOR_KEYS;

    let js = format!(
        r#"(function(){{
var p=app.project;if(!p)return "No project";
var c=p.activeItem;if(!c||!(c instanceof CompItem))return "Open a composition first";
var list={keys_js};
var reqFont={req_font_js};
function getTP(ly){{var g=ly.property("ADBE Text Properties");return (g&&g.property("ADBE Text Document"))||ly.property("Source Text");}}
{bake_js}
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
  var prevStyle=null;
  for(var r=c.numLayers;r>=1;r--){{
    var rl=c.layer(r);
    var cm=rl.comment||"";
    if(cm==="ARS_SUB_MARKED"||cm==="ARS_SUB_KEYED"||cm==="ARS_SUB"){{
      if(!prevStyle){{
        try{{
          var ptp=getTP(rl);
          if(ptp){{
            var pd=null;
            if(cm==="ARS_SUB_KEYED"&&ptp.numKeys>0){{
              for(var pk=1;pk<=ptp.numKeys;pk++){{
                var candD=ptp.keyValue(pk);
                if(String(candD.text||"").length){{pd=candD;break;}}
              }}
            }}
            if(!pd)pd=ptp.value;
            if(pd){{
              var ps={{font:"",fb:false,fi:false,ac:false,sc:false,tr:0,af:true,fc:[1,1,1],as0:false,stc:[0,0,0],sof:false,jObj:null,vs:null,hs:null,bs:null,al:true,ld:null}};
              try{{ps.font=String(pd.font||"");}}catch(e){{}}
              try{{ps.fb=!!pd.fauxBold;}}catch(e){{}}
              try{{ps.fi=!!pd.fauxItalic;}}catch(e){{}}
              try{{ps.ac=!!pd.allCaps;}}catch(e){{}}
              try{{ps.sc=!!pd.smallCaps;}}catch(e){{}}
              try{{ps.tr=pd.tracking||0;}}catch(e){{}}
              try{{ps.af=!!pd.applyFill;}}catch(e){{}}
              if(ps.af){{try{{ps.fc=pd.fillColor;}}catch(e){{}}}}
              try{{ps.as0=!!pd.applyStroke;}}catch(e){{}}
              if(ps.as0){{
                try{{ps.stc=pd.strokeColor;}}catch(e){{}}
                try{{ps.sof=!!pd.strokeOverFill;}}catch(e){{}}
              }}
              try{{ps.jObj=pd.justification;}}catch(e){{}}
              try{{if(typeof pd.verticalScale==="number")ps.vs=pd.verticalScale;}}catch(e){{}}
              try{{if(typeof pd.horizontalScale==="number")ps.hs=pd.horizontalScale;}}catch(e){{}}
              try{{if(typeof pd.baselineShift==="number")ps.bs=pd.baselineShift;}}catch(e){{}}
              try{{ps.al=!!pd.autoLeading;if(!ps.al&&typeof pd.leading==="number"&&pd.leading>0)ps.ld=pd.leading;}}catch(e){{}}
              prevStyle=ps;
            }}
          }}
        }}catch(e){{}}
      }}
      rl.remove();
    }}
  }}
  var ly=c.layers.addText(list[0][1].replace(/\n/g,"\r"));
  ly.name="Ars Subtitles";
  ly.comment="ARS_SUB_KEYED";
  var tp=getTP(ly);
  function styleTD(d,txt){{
    d.text=txt.replace(/\n/g,"\r");
    if(prevStyle){{
      if(prevStyle.font){{try{{d.font=prevStyle.font;}}catch(e){{}}}}
      try{{d.fauxBold=prevStyle.fb;}}catch(e){{}}
      try{{d.fauxItalic=prevStyle.fi;}}catch(e){{}}
      try{{d.allCaps=prevStyle.ac;}}catch(e){{}}
      try{{d.smallCaps=prevStyle.sc;}}catch(e){{}}
      try{{d.tracking=prevStyle.tr;}}catch(e){{}}
      if(prevStyle.vs!==null){{try{{d.verticalScale=prevStyle.vs;}}catch(e){{}}}}
      if(prevStyle.hs!==null){{try{{d.horizontalScale=prevStyle.hs;}}catch(e){{}}}}
      if(prevStyle.bs!==null){{try{{d.baselineShift=prevStyle.bs;}}catch(e){{}}}}
      try{{
        if(prevStyle.al){{d.autoLeading=true;}}
        else if(prevStyle.ld!==null){{d.leading=prevStyle.ld;}}
      }}catch(e){{}}
    }}
    if(reqFont){{try{{d.font=reqFont;}}catch(e){{}}}}
    try{{d.fontSize={fs:.1};}}catch(e){{}}
    try{{d.applyFill=prevStyle?prevStyle.af:true;}}catch(e){{}}
    if(!prevStyle||prevStyle.af){{try{{d.fillColor=prevStyle?prevStyle.fc:[1,1,1];}}catch(e){{}}}}
    if({ol:.2}>0.05){{
      try{{d.applyStroke=true;d.strokeColor=(prevStyle&&prevStyle.as0)?prevStyle.stc:[0,0,0];d.strokeWidth={ol:.1};d.strokeOverFill=(prevStyle&&prevStyle.as0)?prevStyle.sof:false;}}catch(e){{}}
    }}else{{
      try{{d.applyStroke=false;}}catch(e){{}}
    }}
    try{{d.justification=(prevStyle&&prevStyle.jObj!==null)?prevStyle.jObj:ParagraphJustification.CENTER_JUSTIFY;}}catch(e){{}}
    return d;
  }}
  // Initialize the base document with non-empty text and apply fontSize AFTER setting d.text
  // so AE's Character panel default size cannot leak onto keyframe 1.
  tp.setValue(styleTD(tp.value,list[0][1]));
  for(var i=0;i<list.length;i++){{
    tp.setValueAtTime(list[i][0],styleTD(tp.value,list[i][1]));
  }}
  for(var h=1;h<=tp.numKeys;h++){{
    try{{tp.setInterpolationTypeAtKey(h,KeyframeInterpolationType.HOLD,KeyframeInterpolationType.HOLD);}}catch(e){{}}
    try{{
      var chk=tp.keyValue(h);
      if(String(chk.text||"").length && Math.abs((chk.fontSize||0)-{fs:.1})>0.25){{
        chk.fontSize={fs:.1};
        tp.setValueAtKey(h,chk);
      }}
    }}catch(e){{}}
  }}
  ly.inPoint={layer_in:.4};
  ly.outPoint=Math.max({layer_in:.4}+0.04,{last_end:.4});
  bakeAnchorKeys(ly,{fs:.1});
  setPos(ly,c.width*0.5,c.height*{yp:.4});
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
            "Applied Text layer ({cue_count} cues · editable per word)."
        )),
        Ok(msg) | Err(msg) => {
            log_line(&format!("AddSubtitles error: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn update_subtitle_font(suites: &AeSuites, font_ps: &str) -> AeFeedback {
    let font_ps = font_ps.trim();
    if font_ps.is_empty() {
        return AeFeedback::err("No font selected.");
    }
    let font_js = js_str(font_ps);
    let bake_js = JS_BAKE_ANCHOR_KEYS;
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
function getTP(ly){{var g=ly.property("ADBE Text Properties");return (g&&g.property("ADBE Text Document"))||ly.property("Source Text");}}
{bake_js}
var targetFont={font_js};
var updated=0;
app.beginUndoGroup("Ars: Subtitle Font");
try{{
  var maxL=Math.min(c.numLayers,64);
  for(var k=1;k<=maxL;k++){{
    var ly=c.layer(k);
    var cm=ly.comment||"";
    if(cm==="ARS_SUB_KEYED"){{
      var tp=getTP(ly);
      if(!tp)continue;
      var nk=tp.numKeys||0;
      for(var i=1;i<=nk;i++){{
        var td=tp.keyValue(i);
        var curF="";try{{curF=String(td.font||"");}}catch(e){{}}
        if(curF!==targetFont){{
          try{{
            td.font=targetFont;
            tp.setValueAtKey(i,td);
          }}catch(e){{}}
        }}
        try{{tp.setInterpolationTypeAtKey(i,KeyframeInterpolationType.HOLD,KeyframeInterpolationType.HOLD);}}catch(e){{}}
      }}
      for(var ci=tp.numKeys;ci>=2;ci--){{
        try{{
          var dCur=tp.keyValue(ci);
          var dPrev=tp.keyValue(ci-1);
          var tCur=String(dCur.text||"");
          var tPrev=String(dPrev.text||"");
          var fsSame=(Math.abs((dCur.fontSize||0)-(dPrev.fontSize||0))<0.25);
          if(tCur===tPrev && (tCur==="" || fsSame)){{tp.removeKey(ci);}}
        }}catch(e){{}}
      }}
      var fbFs=48;
      for(var f0=1;f0<=tp.numKeys;f0++){{
        var d0=tp.keyValue(f0);
        if(String(d0.text||"").length){{try{{fbFs=d0.fontSize||48;}}catch(e){{}}break;}}
      }}
      bakeAnchorKeys(ly,fbFs);
      updated++;
      break;
    }}
    if(cm==="ARS_SUB_MARKED"){{
      var tpM=getTP(ly);
      if(tpM){{
        var tdM=tpM.value;
        try{{tdM.font=targetFont;tpM.setValue(tdM);}}catch(e){{}}
        bakeAnchorKeys(ly,tdM.fontSize||48);
        updated++;
      }}
      break;
    }}
    if(cm==="ARS_SUB"){{
      var tpL=getTP(ly);
      if(tpL){{
        var tdL=tpL.value;
        try{{tdL.font=targetFont;tpL.setValue(tdL);}}catch(e){{}}
        updated++;
      }}
    }}
  }}
  if(updated>0){{try{{c.time=c.time;}}catch(e){{}}}}
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return updated>0?"OK":"No subtitle layer found";
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok(format!(
            "Font set to {} across all cues.",
            crate::sys_fonts::display_name_for_ps(font_ps)
        )),
        Ok(msg) | Err(msg) => {
            log_line(&format!("update_subtitle_font failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn sync_subtitle_font_from_playhead(suites: &AeSuites) -> AeFeedback {
    let bake_js = JS_BAKE_ANCHOR_KEYS;
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "ERR|No active comp";
function getTP(ly){{var g=ly.property("ADBE Text Properties");return (g&&g.property("ADBE Text Document"))||ly.property("Source Text");}}
function readFont(td){{try{{return String(td.font||"");}}catch(e){{return "";}}}}
function rgbKey(a){{if(!a||a.length<3)return "";return Math.round(a[0]*1000)+","+Math.round(a[1]*1000)+","+Math.round(a[2]*1000);}}
{bake_js}
var ly=null;
var sl=c.selectedLayers;
if(sl){{for(var s=0;s<sl.length;s++){{if((sl[s].comment||"")==="ARS_SUB_KEYED"){{ly=sl[s];break;}}}}}}
if(!ly){{
  var maxL=Math.min(c.numLayers,64);
  for(var k=1;k<=maxL;k++){{if((c.layer(k).comment||"")==="ARS_SUB_KEYED"){{ly=c.layer(k);break;}}}}
}}
if(!ly)return "ERR|No subtitle Text layer found";
var tp=getTP(ly);
if(!tp||tp.numKeys<1)return "ERR|No subtitle cues found";
var src=tp.value;
if(!readFont(src)){{
  for(var f1=1;f1<=tp.numKeys;f1++){{
    var d1=tp.keyValue(f1);
    if(String(d1.text||"").length){{src=d1;break;}}
  }}
}}
var st={{
  font:readFont(src),
  fb:false,fi:false,ac:false,sc:false,tr:0,
  vs:null,hs:null,bs:null,
  al:true,ld:null,
  as0:false,stc:[0,0,0],stw:0,sof:false,
  af:true,fc:[1,1,1],fcKey:"",
  jObj:null
}};
try{{st.fb=!!src.fauxBold;}}catch(e){{}}
try{{st.fi=!!src.fauxItalic;}}catch(e){{}}
try{{st.ac=!!src.allCaps;}}catch(e){{}}
try{{st.sc=!!src.smallCaps;}}catch(e){{}}
try{{if(typeof src.tracking==="number")st.tr=src.tracking;}}catch(e){{}}
try{{if(typeof src.verticalScale==="number")st.vs=src.verticalScale;}}catch(e){{}}
try{{if(typeof src.horizontalScale==="number")st.hs=src.horizontalScale;}}catch(e){{}}
try{{if(typeof src.baselineShift==="number")st.bs=src.baselineShift;}}catch(e){{}}
try{{st.al=!!src.autoLeading;if(!st.al&&typeof src.leading==="number"&&src.leading>0)st.ld=src.leading;}}catch(e){{}}
try{{st.as0=!!src.applyStroke;if(st.as0){{st.stc=src.strokeColor;st.stw=src.strokeWidth||0;st.sof=!!src.strokeOverFill;}}}}catch(e){{}}
try{{st.af=!!src.applyFill;if(st.af){{st.fc=src.fillColor;st.fcKey=rgbKey(st.fc);}}}}catch(e){{}}
try{{st.jObj=src.justification;}}catch(e){{}}
app.beginUndoGroup("Ars: Sync Subtitle Style");
try{{
  if(tp.numKeys>=2 && String(tp.keyValue(1).text||"")===""){{
    try{{tp.removeKey(1);}}catch(e){{}}
  }}
  var nk=tp.numKeys;
  for(var i=1;i<=nk;i++){{
    var td=tp.keyValue(i);
    var changed=false;
    if(st.font){{
      var curF="";try{{curF=String(td.font||"");}}catch(e){{}}
      if(curF!==st.font){{try{{td.font=st.font;changed=true;}}catch(e){{}}}}
    }}
    try{{if(!!td.fauxBold!==st.fb){{td.fauxBold=st.fb;changed=true;}}}}catch(e){{}}
    try{{if(!!td.fauxItalic!==st.fi){{td.fauxItalic=st.fi;changed=true;}}}}catch(e){{}}
    try{{if(!!td.allCaps!==st.ac){{td.allCaps=st.ac;changed=true;}}}}catch(e){{}}
    try{{if(!!td.smallCaps!==st.sc){{td.smallCaps=st.sc;changed=true;}}}}catch(e){{}}
    try{{if(typeof td.tracking==="number"&&Math.abs(td.tracking-st.tr)>0.01){{td.tracking=st.tr;changed=true;}}}}catch(e){{}}
    if(st.vs!==null){{try{{if(typeof td.verticalScale==="number"&&Math.abs(td.verticalScale-st.vs)>0.01){{td.verticalScale=st.vs;changed=true;}}}}catch(e){{}}}}
    if(st.hs!==null){{try{{if(typeof td.horizontalScale==="number"&&Math.abs(td.horizontalScale-st.hs)>0.01){{td.horizontalScale=st.hs;changed=true;}}}}catch(e){{}}}}
    if(st.bs!==null){{try{{if(typeof td.baselineShift==="number"&&Math.abs(td.baselineShift-st.bs)>0.01){{td.baselineShift=st.bs;changed=true;}}}}catch(e){{}}}}
    try{{
      if(st.al){{
        if(!td.autoLeading){{td.autoLeading=true;changed=true;}}
      }}else if(st.ld!==null){{
        if(!!td.autoLeading||(typeof td.leading==="number"&&Math.abs(td.leading-st.ld)>0.05)){{
          td.leading=st.ld;changed=true;
        }}
      }}
    }}catch(e){{}}
    try{{
      var curAs=!!td.applyStroke;
      if(curAs!==st.as0){{
        td.applyStroke=st.as0;
        if(st.as0){{td.strokeColor=st.stc;td.strokeWidth=st.stw;td.strokeOverFill=st.sof;}}
        changed=true;
      }}else if(st.as0){{
        if(rgbKey(td.strokeColor)!==rgbKey(st.stc)||Math.abs((td.strokeWidth||0)-st.stw)>0.05||(!!td.strokeOverFill)!==st.sof){{
          td.strokeColor=st.stc;td.strokeWidth=st.stw;td.strokeOverFill=st.sof;changed=true;
        }}
      }}
    }}catch(e){{}}
    if(st.jObj!==null){{try{{if(td.justification!==st.jObj){{td.justification=st.jObj;changed=true;}}}}catch(e){{}}}}
    if(changed){{
      tp.setValueAtKey(i,td);
    }}
    try{{tp.setInterpolationTypeAtKey(i,KeyframeInterpolationType.HOLD,KeyframeInterpolationType.HOLD);}}catch(e){{}}
  }}
  for(var ci=tp.numKeys;ci>=2;ci--){{
    try{{
      var dCur=tp.keyValue(ci);
      var dPrev=tp.keyValue(ci-1);
      var tCur=String(dCur.text||"");
      var tPrev=String(dPrev.text||"");
      var fsSame=(Math.abs((dCur.fontSize||0)-(dPrev.fontSize||0))<0.25);
      if(tCur===tPrev && (tCur==="" || fsSame)){{tp.removeKey(ci);}}
    }}catch(e){{}}
  }}
  var fbFs=48;
  for(var f0=1;f0<=tp.numKeys;f0++){{
    var d0=tp.keyValue(f0);
    if(String(d0.text||"").length){{try{{fbFs=d0.fontSize||48;}}catch(e){{}}break;}}
  }}
  bakeAnchorKeys(ly,fbFs);
  try{{c.time=c.time;}}catch(e){{}}
}}catch(e){{return "ERR|"+e.toString();}}finally{{app.endUndoGroup();}}
return "OK|"+st.font;
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(ref r) if let Some(ps) = r.strip_prefix("OK|") => AeFeedback::ok(format!(
            "Synced {} + Character style to all cues.",
            crate::sys_fonts::display_name_for_ps(ps.trim())
        )),
        Ok(ref r) if let Some(err) = r.strip_prefix("ERR|") => AeFeedback::err(err.to_owned()),
        Ok(msg) | Err(msg) => {
            log_line(&format!("sync_subtitle_font_from_playhead failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn update_subtitle_style(
    suites: &AeSuites,
    style: SubtitleStyle,
    flags: (bool, bool, bool, bool),
) {
    let SubtitleStyle {
        font_size,
        y_percent,
        outline,
        wrap_chars,
    } = style;
    let (update_size, update_y, update_outline, update_wrap) = flags;
    if !update_size && !update_y && !update_outline && !update_wrap {
        return;
    }
    let fs = font_size.clamp(12.0, 200.0);
    let yp = (y_percent / 100.0).clamp(0.1, 0.98);
    let ol = outline.clamp(0.0, 12.0);
    let fx_match = js_str(crate::sub_fx::SUB_FX_MATCH_NAME);
    let bake_js = JS_BAKE_ANCHOR_KEYS;
    let u_size = if update_size { "true" } else { "false" };
    let u_y = if update_y { "true" } else { "false" };
    let u_ol = if update_outline { "true" } else { "false" };
    let u_wrap = if update_wrap { "true" } else { "false" };
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return;
function getTP(ly){{var g=ly.property("ADBE Text Properties");return (g&&g.property("ADBE Text Document"))||ly.property("Source Text");}}
function charCols(ch){{var k=ch.charCodeAt(0);if((k>=0x1100&&k<=0x115F)||(k>=0x2E80&&k<=0xA4CF)||(k>=0xAC00&&k<=0xD7A3)||(k>=0xF900&&k<=0xFAFF)||(k>=0xFF00&&k<=0xFF60)||(k>=0xFFE0&&k<=0xFFE6))return 2;return 1;}}
function strCols(s){{var n=0;for(var i=0;i<s.length;i++)n+=charCols(s.charAt(i));return n;}}
function isPunct(s){{if(!s.length)return false;return ",;:—-.?!…、。，！？".indexOf(s.charAt(s.length-1))>=0;}}
function wrapSub(txt,maxC){{
  var flat=String(txt||"").replace(/\r\n|\r|\n/g," ").replace(/[ \t]+/g," ").replace(/^ | $/g,"");
  if(!flat.length||maxC<=0)return flat;
  var total=strCols(flat);
  if(total<=maxC)return flat;
  var words=flat.split(" ");
  if(words.length<=1){{
    var nl=Math.max(2,Math.ceil(total/maxC)),tgt=Math.ceil(total/nl),res=[],cur="",cc=0;
    for(var i=0;i<flat.length;i++){{
      var ch=flat.charAt(i),w=charCols(ch);
      if(cur.length&&(cc+w>maxC||(res.length+1<nl&&cc>=tgt&&isPunct(cur)))){{res.push(cur);cur="";cc=0;}}
      cur+=ch;cc+=w;
    }}
    if(cur.length)res.push(cur);
    return res.join("\r");
  }}
  var wc=[],j;for(j=0;j<words.length;j++)wc.push(strCols(words[j]));
  var nLines=Math.max(2,Math.ceil(total/maxC));
  if(nLines===2){{
    var best=1,bestS=1e9,lc=0;
    for(j=1;j<words.length;j++){{
      lc+=wc[j-1]+(j>1?1:0);
      var rc=Math.max(0,total-lc-1);
      var ov=Math.max(0,lc-maxC)+Math.max(0,rc-maxC);
      var sc=Math.abs(lc-rc)+ov*100-(isPunct(words[j-1])?6:0);
      if(sc<bestS){{bestS=sc;best=j;}}
    }}
    return words.slice(0,best).join(" ")+"\r"+words.slice(best).join(" ");
  }}
  var out=[],st=0,rem=total;
  while(st<words.length){{
    var rl=Math.max(1,nLines-out.length),t2=Math.min(maxC,Math.ceil(rem/rl));
    var en=st+1,c2=wc[st],pe=-1,pc=0;
    while(en<words.length){{
      var nx=c2+1+wc[en];if(nx>maxC)break;
      if(c2>=t2&&rl>1&&(t2-c2)<=(nx-t2))break;
      if(isPunct(words[en-1])&&c2+4>=t2){{pe=en;pc=c2;}}
      c2=nx;en++;
    }}
    if(rl>1&&pe>st){{en=pe;c2=pc;}}
    out.push(words.slice(st,en).join(" "));
    rem=Math.max(0,rem-c2-1);st=en;
  }}
  return out.join("\r");
}}
function setPosY(ly,y){{
  if(ly.locked)return;
  var tr=ly.property("ADBE Transform Group");
  var pos=tr?tr.property("ADBE Position"):ly.property("Position");
  if(!pos||pos.expressionEnabled)return;
  if(pos.dimensionsSeparated && tr){{
    var py=tr.property("ADBE Position_1");
    if(!py||py.numKeys>0||py.expressionEnabled)return;
    if(ly.parent){{
      var oldP=ly.parent;
      try{{ly.parent=null;py.setValue(y);}}catch(e){{}}finally{{try{{ly.parent=oldP;}}catch(e){{}}}}
    }}else{{py.setValue(y);}}
    return;
  }}
  if(pos.numKeys>0)return;
  if(ly.parent){{
    var oldP2=ly.parent;
    try{{
      ly.parent=null;
      var wp=pos.value;
      if(ly.threeDLayer){{pos.setValue([wp[0],y,wp.length>2?wp[2]:0]);}}
      else{{pos.setValue([wp[0],y]);}}
    }}catch(e){{}}finally{{try{{ly.parent=oldP2;}}catch(e){{}}}}
  }}else{{
    var cur=pos.value;
    if(ly.threeDLayer){{pos.setValue([cur[0],y,cur.length>2?cur[2]:0]);}}
    else{{pos.setValue([cur[0],y]);}}
  }}
}}
function applyTD(td){{
  if({u_size}){{try{{td.fontSize={fs:.1};}}catch(e){{}}}}
  if({u_ol}){{
    if({ol:.2}>0.05){{
      try{{
        var hadSt=!!td.applyStroke;
        td.applyStroke=true;
        if(!hadSt){{td.strokeColor=[0,0,0];td.strokeOverFill=false;}}
        td.strokeWidth={ol:.1};
      }}catch(e){{}}
    }}else{{
      try{{td.applyStroke=false;}}catch(e){{}}
    }}
  }}
  if({u_wrap}){{try{{td.text=wrapSub(td.text,{wrap_chars});}}catch(e){{}}}}
}}
{bake_js}
function applyAnchor(ly){{
  bakeAnchorKeys(ly,{fs:.1});
}}
app.beginUndoGroup("Ars: Subtitle Style");
try{{
  var maxL=Math.min(c.numLayers,64);
  for(var k=1;k<=maxL;k++){{
    var ly=c.layer(k);
    var cm=ly.comment||"";
    if(cm==="ARS_SUB_MARKED"){{
      try{{
        if({u_y}){{setPosY(ly,c.height*{yp:.4});}}
        if({u_size}||{u_ol}){{
          var tp=getTP(ly);
          var td=tp.value;
          if({u_size}){{try{{td.fontSize={fs:.1};}}catch(e){{}}}}
          if({u_ol}){{
            if({ol:.2}>0.05){{
              try{{
                var hadStM=!!td.applyStroke;
                td.applyStroke=true;
                if(!hadStM){{td.strokeColor=[0,0,0];td.strokeOverFill=false;}}
                td.strokeWidth={ol:.1};
              }}catch(e){{}}
            }}else{{
              try{{td.applyStroke=false;}}catch(e){{}}
            }}
          }}
          tp.setValue(td);
        }}
        if({u_wrap}||{u_size}){{
          var mk=ly.property("ADBE Marker");
          var mnk=mk?mk.numKeys:0;
          for(var m=1;m<=mnk;m++){{
            var mv=mk.keyValue(m);
            var changedM=false;
            if({u_wrap}&&String(mv.comment||"").length){{
              mv.comment=wrapSub(mv.comment,{wrap_chars}).replace(/\r/g,"\n");
              changedM=true;
            }}
            if({u_size}&&String(mv.chapter||"").length){{
              mv.chapter="";
              changedM=true;
            }}
            if(changedM){{mk.setValueAtKey(m,mv);}}
          }}
        }}
        if({u_size}||{u_wrap}){{applyAnchor(ly);}}
        try{{c.time=c.time;}}catch(e){{}}
      }}catch(e){{}}
      return;
    }}
    if(cm==="ARS_SUB_KEYED"){{
      try{{
        if({u_y}){{setPosY(ly,c.height*{yp:.4});}}
        if({u_size}||{u_ol}||{u_wrap}){{
          var tp2=getTP(ly);
          var nk=tp2.numKeys||0;
          for(var i=1;i<=nk;i++){{
            var td2=tp2.keyValue(i);
            if(!String(td2.text||"").length)continue;
            applyTD(td2);
            tp2.setValueAtKey(i,td2);
          }}
        }}
        if({u_size}||{u_wrap}){{applyAnchor(ly);}}
        try{{c.time=c.time;}}catch(e){{}}
      }}catch(e){{}}
      return;
    }}
    try{{
      var fxP=ly.property("ADBE Effect Parade");
      var fx=fxP?fxP.property({fx_match}):null;
      if(fx){{
        if({u_size}){{fx.property(3).setValue({fs:.1});}}
        if({u_y}){{fx.property(4).setValue({y_percent:.1});}}
        if({u_ol}){{fx.property(5).setValue({ol:.1});}}
        try{{c.time=c.time;}}catch(e){{}}
      }}
    }}catch(e){{}}
  }}
}}finally{{app.endUndoGroup();}}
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
    let bake_js = JS_BAKE_ANCHOR_KEYS;
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
if({layer_index}<1||{layer_index}>c.numLayers)return "Layer missing";
{bake_js}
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
      td.text=String({txt_js}).replace(/\n/g,"\r");
      tp.setValueAtKey({key_index},td);
    }}else{{
      var td2=tp.value;
      td2.text=String({txt_js}).replace(/\n/g,"\r");
      tp.setValue(td2);
    }}
  }}
  bakeAnchorKeys(ly,48);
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

unsafe fn update_subtitle_texts(suites: &AeSuites, edits: &[(i32, i32, String)]) -> AeFeedback {
    if edits.is_empty() {
        return AeFeedback::ok("Subtitle updated.");
    }
    let mut items_js = String::with_capacity(edits.len() * 32 + 2);
    items_js.push('[');
    for (i, (li, ki, txt)) in edits.iter().enumerate() {
        if i > 0 {
            items_js.push(',');
        }
        items_js.push_str(&format!("[{li},{ki},{}]", js_str(txt)));
    }
    items_js.push(']');
    let bake_js = JS_BAKE_ANCHOR_KEYS;
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
var edits={items_js};
{bake_js}
app.beginUndoGroup("Ars: Edit Subtitle");
try{{
  var touched=[];
  for(var e=0;e<edits.length;e++){{
    var li=edits[e][0],ki=edits[e][1],txt=String(edits[e][2]);
    if(li<1||li>c.numLayers)continue;
    var ly=c.layer(li);
    if((ly.comment||"")==="ARS_SUB_MARKED" && ki>0){{
      var mk=ly.property("ADBE Marker");
      if(ki<=mk.numKeys){{
        var mv=mk.keyValue(ki);
        mv.comment=txt;
        mk.setValueAtKey(ki,mv);
      }}
    }}else{{
      var tp=(ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text");
      if(ki>0 && ki<=tp.numKeys){{
        var td=tp.keyValue(ki);
        td.text=txt.replace(/\n/g,"\r");
        tp.setValueAtKey(ki,td);
      }}else{{
        var td2=tp.value;
        td2.text=txt.replace(/\n/g,"\r");
        tp.setValue(td2);
      }}
    }}
    var seen=false;
    for(var t0=0;t0<touched.length;t0++){{if(touched[t0]===li){{seen=true;break;}}}}
    if(!seen)touched.push(li);
  }}
  for(var t1=0;t1<touched.length;t1++){{bakeAnchorKeys(c.layer(touched[t1]),48);}}
  c.time=c.time;
}}catch(err){{return err.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => {
            if edits.len() == 1 {
                AeFeedback::ok("Subtitle updated.")
            } else {
                AeFeedback::ok(format!("Updated {} cues.", edits.len()))
            }
        }
        Ok(msg) | Err(msg) => {
            log_line(&format!("update_subtitle_texts failed: {msg}"));
            AeFeedback::err(msg)
        }
    }
}

unsafe fn update_subtitle_cue_size(
    suites: &AeSuites,
    layer_index: i32,
    key_index: i32,
    font_size: f32,
) -> AeFeedback {
    let fs = font_size.clamp(12.0, 200.0);
    let bake_js = JS_BAKE_ANCHOR_KEYS;
    let js = format!(
        r#"(function(){{
var c=app.project&&app.project.activeItem;
if(!c||!(c instanceof CompItem))return "No active comp";
if({layer_index}<1||{layer_index}>c.numLayers)return "Layer missing";
{bake_js}
app.beginUndoGroup("Ars: Cue Size");
try{{
  var ly=c.layer({layer_index});
  var tp=(ly.property("ADBE Text Properties")&&ly.property("ADBE Text Properties").property("ADBE Text Document"))||ly.property("Source Text");
  if(!tp)return "Text property missing";
  if((ly.comment||"")==="ARS_SUB_MARKED" && {key_index}>0){{
    var mk=ly.property("ADBE Marker");
    if(mk && {key_index}<=mk.numKeys){{
      var mv=mk.keyValue({key_index});
      var baseFs=0;try{{baseFs=tp.value.fontSize||0;}}catch(e){{}}
      mv.chapter=(Math.abs(baseFs-{fs:.1})<0.25)?"":String({fs:.1});
      mk.setValueAtKey({key_index},mv);
    }}
  }}else if((ly.comment||"")==="ARS_SUB_KEYED" && {key_index}>0 && {key_index}<=tp.numKeys){{
    var td=tp.keyValue({key_index});
    td.fontSize={fs:.1};
    tp.setValueAtKey({key_index},td);
  }}else{{
    var td2=tp.value;
    td2.fontSize={fs:.1};
    tp.setValue(td2);
  }}
  bakeAnchorKeys(ly,{fs:.1});
  c.time=c.time;
}}catch(e){{return e.toString();}}finally{{app.endUndoGroup();}}
return "OK";
}})();"#
    );
    match unsafe { exec_script(suites, &js) } {
        Ok(r) if r == "OK" => AeFeedback::ok(format!("Cue size set to {:.0}px.", fs)),
        Ok(msg) | Err(msg) => {
            log_line(&format!("update_subtitle_cue_size failed: {msg}"));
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

    #[test]
    fn keyed_sub_timeline_inserts_blank_keys_for_gaps_and_end() {
        let cues = vec![
            SubCue {
                start_secs: 1.0,
                end_secs: 2.0,
                text: "First".into(),
            },
            SubCue {
                start_secs: 3.5,
                end_secs: 4.5,
                text: "Second".into(),
            },
            SubCue {
                start_secs: 4.5,
                end_secs: 5.5,
                text: "Third".into(),
            },
        ];
        let (keys, count, layer_in, last_end) = build_keyed_sub_timeline(&cues, 0.0, 0.0);
        assert_eq!(count, 3);
        assert!((layer_in - 1.0).abs() < 1e-4);
        assert!((last_end - 5.5).abs() < 1e-4);
        assert_eq!(keys.len(), 5);
        assert_eq!(keys[0], (1.0, "First".into()));
        assert_eq!(keys[1], (2.0, String::new()));
        assert_eq!(keys[2], (3.5, "Second".into()));
        assert_eq!(keys[3], (4.5, "Third".into()));
        assert_eq!(keys[4], (5.5, String::new()));
    }

    #[test]
    fn wrap_subtitle_text_balances_long_lines_and_keeps_short_lines() {
        assert_eq!(wrap_subtitle_text("Why...", 42), "Why...");
        assert_eq!(
            wrap_subtitle_text(
                "Out of a love forced upon me, I now make the ultimate sacrifice",
                42,
            ),
            "Out of a love forced upon me,\nI now make the ultimate sacrifice"
        );
        assert_eq!(
            wrap_subtitle_text(
                "Out of a love forced upon me, I now make the ultimate sacrifice",
                0,
            ),
            "Out of a love forced upon me, I now make the ultimate sacrifice"
        );
        let three = wrap_subtitle_text(
            "Out of a love forced upon me, I now make the ultimate sacrifice",
            28,
        );
        let lines: Vec<&str> = three.lines().collect();
        assert_eq!(lines.len(), 3, "got {three:?}");
        assert!(lines.iter().all(|l| display_cols(l) <= 28), "got {three:?}");
    }

    #[test]
    fn bake_anchor_keys_centers_live_with_source_rect_expression() {
        assert!(JS_BAKE_ANCHOR_KEYS.contains("sourceRectAtTime(time,false)"));
        assert!(JS_BAKE_ANCHOR_KEYS.contains("ap.expressionEnabled=true"));
        assert!(JS_BAKE_ANCHOR_KEYS.contains("is3d?[0,fbY,0]:[0,fbY]"));
        assert!(!JS_BAKE_ANCHOR_KEYS.contains("text.sourceText.style"));
    }
}
