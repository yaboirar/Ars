//! Dynamic bindings to the shared FFmpeg 9.1 libraries (`avutil-61`, `swresample-7`,
//! `avcodec-63`, `avformat-63`). Zero C files, zero new crates, zero link-time dependencies.
//!
//! Every struct size, field offset, and enum value in this module was verified against the
//! headers of FFmpeg 9.1. `installer/ffmpeg.ps1` says which build comes with Ars.
#![allow(non_camel_case_types, clippy::upper_case_acronyms)]
// Part of it is only for graphics cards on Windows.
#![cfg_attr(not(windows), allow(dead_code))]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};

pub const AV_NOPTS_VALUE: i64 = i64::MIN;
pub const AV_TIME_BASE: i64 = 1_000_000;
pub const AVERROR_EOF: c_int = -541_478_725;
pub const AVERROR_EAGAIN: c_int = -11;

pub const AVMEDIA_TYPE_VIDEO: c_int = 0;
pub const AVMEDIA_TYPE_AUDIO: c_int = 1;
pub const AVMEDIA_TYPE_SUBTITLE: c_int = 3;

pub const AV_DISPOSITION_DEFAULT: c_int = 1;
pub const AV_DISPOSITION_FORCED: c_int = 64;
pub const AV_DISPOSITION_ATTACHED_PIC: c_int = 1024;
pub const AV_DISPOSITION_TIMED_THUMBNAILS: c_int = 2048;

pub const AV_HWDEVICE_TYPE_D3D11VA: c_int = 7;

pub const AV_PIX_FMT_NONE: c_int = -1;
pub const AV_PIX_FMT_YUV420P: c_int = 0;
pub const AV_PIX_FMT_YUVJ420P: c_int = 12;
pub const AV_PIX_FMT_NV12: c_int = 23;
pub const AV_PIX_FMT_YUV420P10LE: c_int = 62;
pub const AV_PIX_FMT_P010LE: c_int = 158;
pub const AV_PIX_FMT_D3D11: c_int = 171;

pub const AV_SAMPLE_FMT_S16: c_int = 1;
pub const AV_CH_LAYOUT_STEREO: u64 = 3;
pub const AV_CHANNEL_ORDER_NATIVE: c_int = 1;

pub const AVCOL_RANGE_JPEG: c_int = 2;

pub const AVCOL_TRC_SMPTE2084: c_int = 16;
pub const AVCOL_TRC_ARIB_STD_B67: c_int = 18;

pub const AVCOL_SPC_RGB: c_int = 0;
pub const AVCOL_SPC_BT709: c_int = 1;
pub const AVCOL_SPC_FCC: c_int = 4;
pub const AVCOL_SPC_BT470BG: c_int = 5;
pub const AVCOL_SPC_SMPTE170M: c_int = 6;
pub const AVCOL_SPC_SMPTE240M: c_int = 7;
pub const AVCOL_SPC_BT2020_NCL: c_int = 9;
pub const AVCOL_SPC_BT2020_CL: c_int = 10;
pub const AVCOL_SPC_ICTCP: c_int = 14;

pub const AV_FIELD_TT: c_int = 2;
pub const AV_FIELD_BB: c_int = 3;
pub const AV_FIELD_TB: c_int = 4;
pub const AV_FIELD_BT: c_int = 5;

pub const AVSEEK_FLAG_BACKWARD: c_int = 1;

pub const AVDISCARD_DEFAULT: c_int = 0;
/// Pictures that no other one needs.
pub const AVDISCARD_NONREF: c_int = 8;

pub const AV_PKT_DATA_DISPLAYMATRIX: c_int = 5;

pub const AV_DICT_IGNORE_SUFFIX: c_int = 2;
pub const AV_LOG_QUIET: c_int = -8;

pub const AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX: c_int = 1;

pub const AV_CODEC_ID_H264: c_int = 27;
pub const AV_CODEC_ID_HEVC: c_int = 172;
pub const AV_CODEC_ID_VP9: c_int = 166;
pub const AV_CODEC_ID_AV1: c_int = 222;

pub const AV_CODEC_ID_DVD_SUBTITLE: c_int = 94_208;
pub const AV_CODEC_ID_DVB_SUBTITLE: c_int = 94_209;
pub const AV_CODEC_ID_XSUB: c_int = 94_211;
pub const AV_CODEC_ID_HDMV_PGS_SUBTITLE: c_int = 94_214;
pub const AV_CODEC_ID_DVB_TELETEXT: c_int = 94_215;
pub const AV_CODEC_ID_EIA_608: c_int = 94_218;
pub const AV_CODEC_ID_HDMV_TEXT_SUBTITLE: c_int = 94_231;
pub const AV_CODEC_ID_ARIB_CAPTION: c_int = 94_233;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AVRational {
    pub num: c_int,
    pub den: c_int,
}

impl AVRational {
    pub fn as_f64(self) -> Option<f64> {
        if self.den <= 0 || self.num <= 0 {
            return None;
        }
        let v = f64::from(self.num) / f64::from(self.den);
        v.is_finite().then_some(v)
    }

    pub fn secs(self, ts: i64) -> Option<f64> {
        if ts == AV_NOPTS_VALUE || self.den <= 0 {
            return None;
        }
        let v = ts as f64 * f64::from(self.num) / f64::from(self.den);
        v.is_finite().then_some(v)
    }
}

#[repr(C)]
pub struct AVDictionaryEntry {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AVChannelLayout {
    pub order: c_int,
    pub nb_channels: c_int,
    pub u: u64,
    pub opaque: *mut c_void,
}

impl AVChannelLayout {
    pub const fn stereo() -> Self {
        Self {
            order: AV_CHANNEL_ORDER_NATIVE,
            nb_channels: 2,
            u: AV_CH_LAYOUT_STEREO,
            opaque: null_mut(),
        }
    }
}

#[repr(C)]
pub struct AVBufferRef {
    pub buffer: *mut c_void,
    pub data: *mut u8,
    pub size: usize,
}

#[repr(C)]
pub struct AVD3D11VADeviceContext {
    pub device: *mut c_void,
    pub device_context: *mut c_void,
    pub video_device: *mut c_void,
    pub video_context: *mut c_void,
    pub lock: Option<unsafe extern "C" fn(*mut c_void)>,
    pub unlock: Option<unsafe extern "C" fn(*mut c_void)>,
    pub lock_ctx: *mut c_void,
    pub bind_flags: u32,
    pub misc_flags: u32,
}

#[repr(C)]
pub struct AVPacketSideData {
    pub data: *mut u8,
    pub size: usize,
    pub kind: c_int,
}

#[repr(C)]
pub struct AVCodecHWConfig {
    pub pix_fmt: c_int,
    pub methods: c_int,
    pub device_type: c_int,
}

// Verified byte-offset readers for FFmpeg 9.1 opaque/large structs.
// Using explicit offset reads avoids having to mirror dozens of unused internal fields.
#[inline]
unsafe fn read_at<T: Copy>(base: *const c_void, offset: usize) -> T {
    unsafe { base.cast::<u8>().add(offset).cast::<T>().read() }
}

#[inline]
unsafe fn write_at<T: Copy>(base: *mut c_void, offset: usize, value: T) {
    unsafe { base.cast::<u8>().add(offset).cast::<T>().write(value) }
}

pub unsafe fn hw_device_hwctx(hw_dev: *mut AVBufferRef) -> *mut AVD3D11VADeviceContext {
    unsafe {
        let ctx = (*hw_dev).data.cast::<c_void>();
        read_at::<*mut AVD3D11VADeviceContext>(ctx, 16)
    }
}

// AVFormatContext offsets (sizeof = 488)
pub unsafe fn fmt_iformat_name(fmt: *mut c_void) -> Option<String> {
    unsafe {
        let iformat: *const c_void = read_at(fmt, 8);
        if iformat.is_null() {
            return None;
        }
        let name: *const c_char = read_at(iformat, 0);
        cstr_to_string(name)
    }
}
pub unsafe fn fmt_nb_streams(fmt: *mut c_void) -> u32 {
    unsafe { read_at(fmt, 44) }
}
pub unsafe fn fmt_stream(fmt: *mut c_void, idx: u32) -> *mut c_void {
    unsafe {
        let streams: *const *mut c_void = read_at(fmt, 48);
        *streams.add(idx as usize)
    }
}
pub unsafe fn fmt_nb_chapters(fmt: *mut c_void) -> u32 {
    unsafe { read_at(fmt, 72) }
}
pub unsafe fn fmt_chapter(fmt: *mut c_void, idx: u32) -> *mut c_void {
    unsafe {
        let chapters: *const *mut c_void = read_at(fmt, 80);
        *chapters.add(idx as usize)
    }
}
pub unsafe fn fmt_start_time(fmt: *mut c_void) -> i64 {
    unsafe { read_at(fmt, 96) }
}
pub unsafe fn fmt_duration(fmt: *mut c_void) -> i64 {
    unsafe { read_at(fmt, 104) }
}

// AVChapter offsets (sizeof = 40)
pub unsafe fn chap_time_base(ch: *mut c_void) -> AVRational {
    unsafe { read_at(ch, 8) }
}
pub unsafe fn chap_start(ch: *mut c_void) -> i64 {
    unsafe { read_at(ch, 16) }
}
pub unsafe fn chap_metadata(ch: *mut c_void) -> *const c_void {
    unsafe { read_at(ch, 32) }
}

// AVStream offsets (sizeof = 216)
pub unsafe fn stream_index(st: *mut c_void) -> c_int {
    unsafe { read_at(st, 8) }
}
pub unsafe fn stream_codecpar(st: *mut c_void) -> *mut c_void {
    unsafe { read_at(st, 16) }
}
pub unsafe fn stream_time_base(st: *mut c_void) -> AVRational {
    unsafe { read_at(st, 32) }
}
pub unsafe fn stream_start_time(st: *mut c_void) -> i64 {
    unsafe { read_at(st, 40) }
}
pub unsafe fn stream_duration(st: *mut c_void) -> i64 {
    unsafe { read_at(st, 48) }
}
pub unsafe fn stream_disposition(st: *mut c_void) -> c_int {
    unsafe { read_at(st, 64) }
}
pub unsafe fn stream_metadata(st: *mut c_void) -> *const c_void {
    unsafe { read_at(st, 80) }
}
pub unsafe fn stream_avg_frame_rate(st: *mut c_void) -> AVRational {
    unsafe { read_at(st, 88) }
}
pub unsafe fn stream_r_frame_rate(st: *mut c_void) -> AVRational {
    unsafe { read_at(st, 204) }
}

// AVCodecParameters offsets (sizeof = 184)
pub unsafe fn par_codec_type(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 0) }
}
pub unsafe fn par_codec_id(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 4) }
}
pub unsafe fn par_coded_side_data(par: *mut c_void) -> (*const AVPacketSideData, c_int) {
    unsafe { (read_at(par, 32), read_at(par, 40)) }
}
pub unsafe fn par_format(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 44) }
}
pub unsafe fn par_width(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 72) }
}
pub unsafe fn par_height(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 76) }
}
pub unsafe fn par_sar(par: *mut c_void) -> AVRational {
    unsafe { read_at(par, 80) }
}
pub unsafe fn par_field_order(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 96) }
}
pub unsafe fn par_color_range(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 100) }
}
pub unsafe fn par_color_trc(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 108) }
}
pub unsafe fn par_color_space(par: *mut c_void) -> c_int {
    unsafe { read_at(par, 112) }
}
pub unsafe fn par_ch_layout(par: *mut c_void) -> AVChannelLayout {
    unsafe { read_at(par, 128) }
}

// AVCodecContext offsets (sizeof = 872)
pub type GetFormatFn = unsafe extern "C" fn(*mut c_void, *const c_int) -> c_int;
pub unsafe fn cc_set_pkt_timebase(cc: *mut c_void, tb: AVRational) {
    unsafe { write_at(cc, 92, tb) }
}
pub unsafe fn cc_set_get_format(cc: *mut c_void, cb: Option<GetFormatFn>) {
    unsafe { write_at(cc, 192, cb) }
}
pub unsafe fn cc_set_hw_device_ctx(cc: *mut c_void, ctx: *mut AVBufferRef) {
    unsafe { write_at(cc, 560, ctx) }
}
pub unsafe fn cc_set_thread_count(cc: *mut c_void, count: c_int) {
    unsafe { write_at(cc, 656, count) }
}
/// Which pictures the decoder leaves out.
pub unsafe fn cc_set_skip_frame(cc: *mut c_void, which: c_int) {
    unsafe { write_at(cc, 704, which) }
}
pub unsafe fn cc_sample_rate(cc: *mut c_void) -> c_int {
    unsafe { read_at(cc, 344) }
}
pub unsafe fn cc_ch_layout(cc: *mut c_void) -> AVChannelLayout {
    unsafe { read_at(cc, 352) }
}

// AVPacket offsets (sizeof = 104)
const PKT_PTS: usize = 8;
const PKT_DTS: usize = 16;
pub unsafe fn pkt_size(pkt: *const c_void) -> c_int {
    unsafe { read_at(pkt, 32) }
}
pub unsafe fn pkt_stream_index(pkt: *const c_void) -> c_int {
    unsafe { read_at(pkt, 36) }
}

// AVFrame offsets (sizeof = 424)
pub unsafe fn frame_data(frame: *const c_void, idx: usize) -> *mut u8 {
    unsafe { read_at(frame, idx * 8) }
}
#[cfg(not(windows))]
pub unsafe fn frame_linesize(frame: *const c_void, idx: usize) -> c_int {
    unsafe { read_at(frame, 64 + idx * 4) }
}
/// One pointer for every channel, or one for all of them.
pub unsafe fn frame_planes(frame: *const c_void) -> *const *const u8 {
    unsafe { read_at(frame, 96) }
}
pub unsafe fn frame_width(frame: *const c_void) -> c_int {
    unsafe { read_at(frame, 104) }
}
pub unsafe fn frame_height(frame: *const c_void) -> c_int {
    unsafe { read_at(frame, 108) }
}
pub unsafe fn frame_nb_samples(frame: *const c_void) -> c_int {
    unsafe { read_at(frame, 112) }
}
pub unsafe fn frame_format(frame: *const c_void) -> c_int {
    unsafe { read_at(frame, 116) }
}
pub unsafe fn frame_pts(frame: *const c_void) -> i64 {
    unsafe { read_at(frame, 136) }
}
pub unsafe fn frame_sample_rate(frame: *const c_void) -> c_int {
    unsafe { read_at(frame, 180) }
}
pub unsafe fn frame_best_effort_ts(frame: *const c_void) -> i64 {
    unsafe { read_at(frame, 304) }
}
pub unsafe fn frame_ch_layout(frame: *const c_void) -> AVChannelLayout {
    unsafe { read_at(frame, 384) }
}

pub unsafe fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Defines what is taken from each library, in the order in which they need each other.
macro_rules! libraries {
    ($($library:literal $version:literal {
        $(fn $name:ident($($arg:ty),* $(,)?) $(-> $out:ty)?;)*
    })*) => {
        pub struct FfmpegApi {
            /// Loaded as long as the functions can be called.
            _libraries: Vec<Library>,
            $($(pub $name: unsafe extern "C" fn($($arg),*) $(-> $out)?,)*)*
        }

        /// `None` when a library is missing or is another version than the offsets here are for.
        unsafe fn load_from(dir: &Path) -> Option<FfmpegApi> {
            let mut libraries = Vec::new();
            $(
                let library = Library::load(dir, $library, $version)?;
                $(let $name = unsafe { library.function(concat!(stringify!($name), "\0"))? };)*
                libraries.push(library);
            )*
            let set_log_level: unsafe extern "C" fn(c_int) =
                unsafe { libraries[0].function("av_log_set_level\0")? };
            unsafe { set_log_level(AV_LOG_QUIET) };
            Some(FfmpegApi { _libraries: libraries, $($($name,)*)* })
        }
    };
}

libraries! {
    "avutil" 61 {
        fn av_dict_set(*mut *mut c_void, *const c_char, *const c_char, c_int) -> c_int;
        fn av_dict_get(*const c_void, *const c_char, *const AVDictionaryEntry, c_int) -> *mut AVDictionaryEntry;
        fn av_dict_free(*mut *mut c_void);
        fn av_frame_alloc() -> *mut c_void;
        fn av_frame_free(*mut *mut c_void);
        fn av_buffer_unref(*mut *mut AVBufferRef);
        fn av_hwdevice_ctx_alloc(c_int) -> *mut AVBufferRef;
        fn av_hwdevice_ctx_init(*mut AVBufferRef) -> c_int;
    }
    "swresample" 7 {
        fn swr_alloc_set_opts2(*mut *mut c_void, *const AVChannelLayout, c_int, c_int, *const AVChannelLayout, c_int, c_int, c_int, *mut c_void) -> c_int;
        fn swr_init(*mut c_void) -> c_int;
        fn swr_free(*mut *mut c_void);
        fn swr_convert(*mut c_void, *mut *mut u8, c_int, *const *const u8, c_int) -> c_int;
        fn swr_get_delay(*mut c_void, i64) -> i64;
    }
    "avcodec" 63 {
        fn avcodec_find_decoder(c_int) -> *const c_void;
        fn avcodec_find_decoder_by_name(*const c_char) -> *const c_void;
        fn avcodec_get_name(c_int) -> *const c_char;
        fn avcodec_get_hw_config(*const c_void, c_int) -> *const AVCodecHWConfig;
        fn avcodec_alloc_context3(*const c_void) -> *mut c_void;
        fn avcodec_free_context(*mut *mut c_void);
        fn avcodec_parameters_to_context(*mut c_void, *const c_void) -> c_int;
        fn avcodec_open2(*mut c_void, *const c_void, *mut *mut c_void) -> c_int;
        fn avcodec_send_packet(*mut c_void, *const c_void) -> c_int;
        fn avcodec_receive_frame(*mut c_void, *mut c_void) -> c_int;
        fn avcodec_flush_buffers(*mut c_void);
        fn av_packet_alloc() -> *mut c_void;
        fn av_packet_free(*mut *mut c_void);
    }
    "avformat" 63 {
        fn avformat_open_input(*mut *mut c_void, *const c_char, *const c_void, *mut *mut c_void) -> c_int;
        fn avformat_find_stream_info(*mut c_void, *mut *mut c_void) -> c_int;
        fn avformat_close_input(*mut *mut c_void);
        fn av_read_frame(*mut c_void, *mut c_void) -> c_int;
        fn av_seek_frame(*mut c_void, c_int, i64, c_int) -> c_int;
    }
}

unsafe impl Send for FfmpegApi {}
unsafe impl Sync for FfmpegApi {}

/// One of the FFmpeg libraries.
#[cfg(windows)]
pub struct Library(HMODULE);
#[cfg(not(windows))]
pub struct Library(*mut c_void);

// It is only a number to the system.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    /// `None` when it is missing or is another version.
    pub fn load(dir: &Path, name: &str, version: u32) -> Option<Self> {
        let file = if cfg!(windows) {
            format!("{name}-{version}.dll")
        } else {
            format!("lib{name}.so.{version}")
        };
        let library = Self::open(&dir.join(file))?;
        // SAFETY: every library of FFmpeg has this function.
        let found = unsafe {
            let ask =
                library.function::<unsafe extern "C" fn() -> u32>(&format!("{name}_version\0"))?;
            ask() >> 16
        };
        (found == version).then_some(library)
    }
}

#[cfg(not(windows))]
impl Library {
    fn open(path: &Path) -> Option<Self> {
        use std::os::unix::ffi::OsStrExt;
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        // The libraries find each other by their names, once they are there.
        let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        // Only one that is there may be dropped.
        (!library.is_null()).then(|| Self(library))
    }

    /// `name` ends with a zero. `T` has to be the type of that function.
    pub unsafe fn function<T: Copy>(&self, name: &str) -> Option<T> {
        const { assert!(size_of::<T>() == size_of::<usize>()) };
        let function = unsafe { libc::dlsym(self.0, name.as_ptr().cast()) };
        (!function.is_null()).then(|| unsafe { std::mem::transmute_copy(&function) })
    }
}

#[cfg(not(windows))]
impl Drop for Library {
    fn drop(&mut self) {
        unsafe { libc::dlclose(self.0) };
    }
}

#[cfg(windows)]
impl Library {
    fn open(path: &Path) -> Option<Self> {
        use std::os::windows::ffi::OsStrExt;
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // Its own folder is where it finds the others.
        let flags = LOAD_WITH_ALTERED_SEARCH_PATH;
        let library = unsafe { LoadLibraryExW(path.as_ptr(), null_mut(), flags) };
        (!library.is_null()).then_some(Self(library))
    }

    /// `name` ends with a zero. `T` has to be the type of that function.
    pub unsafe fn function<T: Copy>(&self, name: &str) -> Option<T> {
        const { assert!(size_of::<T>() == size_of::<usize>()) };
        let function = unsafe { GetProcAddress(self.0, name.as_ptr())? };
        Some(unsafe { std::mem::transmute_copy(&function) })
    }
}

#[cfg(windows)]
impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

pub fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        if cfg!(windows) {
            dirs.push(parent.join("ffmpeg"));
            dirs.push(parent.to_path_buf());
        } else {
            // Beside the app, or where a package puts it. The programs look for them there too.
            dirs.push(parent.join("lib"));
            dirs.extend(parent.parent().map(|prefix| prefix.join("lib/ars/lib")));
        }
    }
    if cfg!(any(debug_assertions, test)) {
        let folder = if cfg!(windows) { "ffmpeg" } else { "lib" };
        let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        dirs.push(target.join(folder));
    }
    dirs
}

pub fn api() -> Option<&'static FfmpegApi> {
    static API: OnceLock<Option<FfmpegApi>> = OnceLock::new();
    API.get_or_init(|| {
        let mut dirs = candidate_dirs().into_iter();
        dirs.find_map(|dir| unsafe { load_from(&dir) })
    })
    .as_ref()
}

pub fn dict_tag(api: &FfmpegApi, dict: *const c_void, key: &CStr) -> Option<String> {
    if dict.is_null() {
        return None;
    }
    let entry = unsafe { (api.av_dict_get)(dict, key.as_ptr(), null(), AV_DICT_IGNORE_SUFFIX) };
    if entry.is_null() {
        return None;
    }
    unsafe { cstr_to_string((*entry).value) }
}

pub fn c_path_arg(path: &Path) -> Option<CString> {
    let path = crate::engine::extended_path(path);
    CString::new(format!("file:{}", path.to_str()?)).ok()
}

pub struct AvDict(*mut c_void);

impl AvDict {
    pub fn new() -> Self {
        Self(null_mut())
    }

    pub fn set(&mut self, api: &FfmpegApi, key: &CStr, val: &CStr) {
        unsafe {
            (api.av_dict_set)(&mut self.0, key.as_ptr(), val.as_ptr(), 0);
        }
    }

    pub fn as_mut_ptr(&mut self) -> *mut *mut c_void {
        &mut self.0
    }
}

impl Drop for AvDict {
    fn drop(&mut self) {
        if !self.0.is_null()
            && let Some(api) = api()
        {
            unsafe { (api.av_dict_free)(&mut self.0) };
        }
    }
}

pub struct AvFrame {
    raw: *mut c_void,
}

unsafe impl Send for AvFrame {}
unsafe impl Sync for AvFrame {}

impl AvFrame {
    pub fn alloc(api: &FfmpegApi) -> Option<Self> {
        let raw = unsafe { (api.av_frame_alloc)() };
        (!raw.is_null()).then_some(Self { raw })
    }

    pub fn as_mut_ptr(&mut self) -> *mut c_void {
        self.raw
    }

    pub fn data(&self, idx: usize) -> *mut u8 {
        unsafe { frame_data(self.raw, idx) }
    }

    /// From one row to the next.
    #[cfg(not(windows))]
    pub fn row_bytes(&self, idx: usize) -> c_int {
        unsafe { frame_linesize(self.raw, idx) }
    }

    pub fn planes(&self) -> *const *const u8 {
        unsafe { frame_planes(self.raw) }
    }

    pub fn width(&self) -> u32 {
        unsafe { frame_width(self.raw).max(0) as u32 }
    }

    pub fn height(&self) -> u32 {
        unsafe { frame_height(self.raw).max(0) as u32 }
    }

    pub fn nb_samples(&self) -> c_int {
        unsafe { frame_nb_samples(self.raw) }
    }

    pub fn format(&self) -> c_int {
        unsafe { frame_format(self.raw) }
    }

    pub fn sample_rate(&self) -> c_int {
        unsafe { frame_sample_rate(self.raw) }
    }

    pub fn ch_layout(&self) -> AVChannelLayout {
        unsafe { frame_ch_layout(self.raw) }
    }

    pub fn best_pts(&self) -> i64 {
        unsafe {
            let best = frame_best_effort_ts(self.raw);
            if best != AV_NOPTS_VALUE {
                best
            } else {
                frame_pts(self.raw)
            }
        }
    }
}

impl Drop for AvFrame {
    fn drop(&mut self) {
        if !self.raw.is_null()
            && let Some(api) = api()
        {
            unsafe { (api.av_frame_free)(&mut self.raw) };
        }
    }
}

pub struct AvPacket {
    raw: *mut c_void,
}

unsafe impl Send for AvPacket {}

impl AvPacket {
    pub fn alloc(api: &FfmpegApi) -> Option<Self> {
        let raw = unsafe { (api.av_packet_alloc)() };
        (!raw.is_null()).then_some(Self { raw })
    }

    pub fn as_ptr(&self) -> *const c_void {
        self.raw
    }

    pub fn as_mut_ptr(&self) -> *mut c_void {
        self.raw
    }

    pub fn size(&self) -> usize {
        unsafe { pkt_size(self.raw).max(0) as usize }
    }

    /// When it is to be decoded, or else shown.
    pub fn due(&self) -> i64 {
        let [pts, dts] = [PKT_PTS, PKT_DTS].map(|field| unsafe { read_at(self.raw, field) });
        if dts == AV_NOPTS_VALUE { pts } else { dts }
    }

    /// When its picture is shown.
    pub fn shown_at(&self) -> i64 {
        unsafe { read_at(self.raw, PKT_PTS) }
    }

    /// Moves both of its times.
    pub fn move_by(&self, ticks: i64) {
        for field in [PKT_PTS, PKT_DTS] {
            let time: i64 = unsafe { read_at(self.raw, field) };
            if ticks != 0 && time != AV_NOPTS_VALUE {
                unsafe { write_at(self.raw, field, time.saturating_add(ticks)) };
            }
        }
    }

    pub fn stream_index(&self) -> c_int {
        unsafe { pkt_stream_index(self.raw) }
    }
}

impl Drop for AvPacket {
    fn drop(&mut self) {
        if !self.raw.is_null()
            && let Some(api) = api()
        {
            unsafe { (api.av_packet_free)(&mut self.raw) };
        }
    }
}

pub struct AvFormat(pub *mut c_void);

unsafe impl Send for AvFormat {}

impl Drop for AvFormat {
    fn drop(&mut self) {
        if !self.0.is_null()
            && let Some(api) = api()
        {
            unsafe { (api.avformat_close_input)(&mut self.0) };
        }
    }
}

pub struct AvCodecCtx(pub *mut c_void);

unsafe impl Send for AvCodecCtx {}

impl Drop for AvCodecCtx {
    fn drop(&mut self) {
        if !self.0.is_null()
            && let Some(api) = api()
        {
            unsafe { (api.avcodec_free_context)(&mut self.0) };
        }
    }
}

pub struct SwrCtx(pub *mut c_void);

unsafe impl Send for SwrCtx {}

impl Drop for SwrCtx {
    fn drop(&mut self) {
        if !self.0.is_null()
            && let Some(api) = api()
        {
            unsafe { (api.swr_free)(&mut self.0) };
        }
    }
}
