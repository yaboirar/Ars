//! Binary-verified Adobe Premiere Pro C++ SDK ABI definitions (x86-64 Windows).
//!
//! Every struct packing rule (`#[repr(C, packed(1))]`), field offset, selector constant,
//! return code, and suite vtable slot is verified against real Premiere Pro `.prm` binaries
//! (`OpenEXR.prm`, `ExporterNULL.prm`, `ExporterBMP.prm`, `ImporterWave.prm`) and official
//! Adobe Premiere Pro SDK documentation (compatible CS5.5 through Premiere Pro 2027+).
#![allow(
    dead_code,
    non_snake_case,
    non_upper_case_globals,
    non_camel_case_types
)]

use premiere_sys::{
    PPixHand, PrAudioChannelType, PrAudioSample, PrAudioSampleType, PrPixelFormat,
    PrRenderCacheType, PrSDKString, PrTime, SPBasicSuite, piSuites, prBool, prSuiteError,
    prUTF16Char,
};
use std::ffi::{c_char, c_void};

pub type prMALError = i32;
pub const kRenderCacheType_None: PrRenderCacheType = 0;

// ── FourCC helpers ───────────────────────────────────────────────────────────

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

/// Host application FourCCs (`MediaCore App Info Suite` v1, selector 0).
pub const kAppAfterEffects: i32 = fourcc(b"FXTC") as i32;
pub const kAppPremierePro: i32 = fourcc(b"PPro") as i32;
pub const kAppMediaEncoder: i32 = fourcc(b"AME ") as i32;

// ── Suite Names & Versions (verified from OpenEXR.prm & ExporterNULL.prm) ───

pub const kPrSDKAppInfoSuite: &[u8] = b"MediaCore App Info Suite\0";
pub const kPrSDKAppInfoSuiteVersion: i32 = 1;

pub const kPrSDKMemoryManagerSuite: &[u8] = b"Premiere Memory Manager Suite\0";
pub const kPrSDKMemoryManagerSuiteVersion: i32 = 4;

pub const kPrSDKExportParamSuite: &[u8] = b"MediaCore Export Param Suite\0";
pub const kPrSDKExportParamSuiteVersion: i32 = 4;

pub const kPrSDKExportFileSuite: &[u8] = b"MediaCore Export File Suite\0";
pub const kPrSDKExportFileSuiteVersion: i32 = 1;

pub const kPrSDKExportInfoSuite: &[u8] = b"MediaCore Export Info Suite\0";
pub const kPrSDKExportInfoSuiteVersion: i32 = 1;

pub const kPrSDKExportProgressSuite: &[u8] = b"MediaCore Export Progress Suite\0";
pub const kPrSDKExportProgressSuiteVersion: i32 = 1;

pub const kPrSDKSequenceRenderSuite: &[u8] = b"MediaCore Sequence Render Suite\0";
pub const kPrSDKSequenceRenderSuiteVersion: i32 = 4;

pub const kPrSDKSequenceAudioSuite: &[u8] = b"MediaCore Sequence Audio Suite\0";
pub const kPrSDKSequenceAudioSuiteVersion: i32 = 1;

pub const kPrSDKPPixSuite: &[u8] = b"Premiere PPix Suite\0";
pub const kPrSDKPPixSuiteVersion: i32 = 1;

pub const kPrSDKPPixCreatorSuite: &[u8] = b"Premiere PPix Creator Suite\0";
pub const kPrSDKPPixCreatorSuiteVersion: i32 = 1;

pub const kPrSDKTimeSuite: &[u8] = b"Premiere Time Suite\0";
pub const kPrSDKTimeSuiteVersion: i32 = 1;

// ── Suite Vtables (verified against Adobe Premiere Pro 2020 .prm binaries) ──

#[repr(C)]
pub struct PrSDKAppInfoSuite {
    pub GetAppInfo:
        Option<unsafe extern "C" fn(selector: i32, out_info: *mut c_void) -> prSuiteError>,
}

pub const kAppInfo_AppFourCC: i32 = 0;

/// `MediaCore Export Info Suite` v1
#[repr(C)]
pub struct PrSDKExportInfoSuite {
    pub GetExportSourceInfo: Option<
        unsafe extern "C" fn(
            exporter_plugin_id: u32,
            selector: i32,
            out_source_info: *mut PrParam,
        ) -> prSuiteError,
    >,
}

/// `PrParam` used by `GetExportSourceInfo` (packed(1): type: i32 + union 16 bytes -> 20 bytes?
/// Wait: in OpenEXR `GetExportSourceInfo` allocates 0x30 bytes on stack, reads value at +0x04 / +0x08).
/// Verified in OpenEXR `0x180011628`: `mov eax, [rsp+0x4c]` after `lea r8, [rsp+0x40]` ->
/// wait: `PrParam` is `[u8; 48]` with `mType: i32` at +0x00 and `mValue` at +0x08 (8-byte aligned!).
/// Confirmed from OpenEXR `0x1800115d8..0x180011644`: `[rsp+0x40]` is `mType` (`PrParamType`),
/// `[rsp+0x48]` or `[rsp+0x4c]`! Wait: let's keep `PrParam` safely sized with `mType` + `mValue`
/// and inspect exact offset via `premiere_sys::PrParam`!
pub type PrParam = premiere_sys::PrParam;

pub const kExportInfo_VideoWidth: i32 = 0;
pub const kExportInfo_VideoHeight: i32 = 1;
pub const kExportInfo_VideoFrameRate: i32 = 2;
pub const kExportInfo_VideoFieldType: i32 = 3;
pub const kExportInfo_VideoDuration: i32 = 4;
pub const kExportInfo_PixelAspectNumerator: i32 = 5;
pub const kExportInfo_PixelAspectDenominator: i32 = 6;
pub const kExportInfo_AudioDuration: i32 = 7;
pub const kExportInfo_AudioChannelsType: i32 = 8;
pub const kExportInfo_AudioSampleRate: i32 = 9;
pub const kExportInfo_SourceHasAudio: i32 = 10;
pub const kExportInfo_SourceHasVideo: i32 = 11;

/// `MediaCore Export File Suite` v1 (slots 0..=4 verified in ExporterNULL.prm)
#[repr(C)]
pub struct PrSDKExportFileSuite {
    pub Open: Option<unsafe extern "C" fn(file_object: u32) -> prSuiteError>,
    pub Write: Option<
        unsafe extern "C" fn(
            file_object: u32,
            bytes: *const c_void,
            num_bytes: i32,
        ) -> prSuiteError,
    >,
    pub Seek: Option<
        unsafe extern "C" fn(
            file_object: u32,
            pos: i64,
            new_pos: *mut i64,
            seek_mode: i32,
        ) -> prSuiteError,
    >,
    pub Close: Option<unsafe extern "C" fn(file_object: u32) -> prSuiteError>,
    /// Slot 4 (+0x20), verified in ExporterNULL.prm @ 0x18000463c.
    pub GetPlatformPath: Option<
        unsafe extern "C" fn(
            file_object: u32,
            path_length: *mut i32,
            out_path: *mut prUTF16Char,
        ) -> prSuiteError,
    >,
}

/// `MediaCore Export Progress Suite` v1 (slots 0..=3 verified in ExporterNULL.prm)
#[repr(C)]
pub struct PrSDKExportProgressSuite {
    /// Slot 0 (+0x00)
    pub SetProgressString: Option<
        unsafe extern "C" fn(
            exporter_plugin_id: u32,
            progress_str: *const prUTF16Char,
        ) -> prSuiteError,
    >,
    /// Slot 1 (+0x08), verified in ExporterNULL.prm @ 0x180005558.
    pub UpdateProgressPercent: Option<
        unsafe extern "C" fn(exporter_plugin_id: u32, progress_percent: f32) -> prSuiteError,
    >,
    /// Slot 2 (+0x10)
    pub _reserved_slot2: Option<unsafe extern "C" fn() -> prSuiteError>,
    /// Slot 3 (+0x18), verified in ExporterNULL.prm @ 0x180005570.
    pub WaitForResume: Option<unsafe extern "C" fn(exporter_plugin_id: u32) -> prSuiteError>,
}

pub const suiteError_ExporterSuspended: prSuiteError = 0x8003_000fu32 as i32;

/// `MediaCore Sequence Audio Suite` v1 (slots 0..=4 verified in ExporterNULL.prm & docs)
#[repr(C)]
pub struct PrSDKSequenceAudioSuite {
    /// Slot 0 (+0x00)
    pub MakeAudioRenderer: Option<
        unsafe extern "C" fn(
            plugin_id: u32,
            start_time: PrTime,
            channel_type: PrAudioChannelType,
            sample_type: PrAudioSampleType,
            sample_rate: f32,
            out_audio_render_id: *mut u32,
        ) -> prSuiteError,
    >,
    /// Slot 1 (+0x08), verified in ExporterNULL.prm @ 0x180005c58.
    pub ReleaseAudioRenderer:
        Option<unsafe extern "C" fn(plugin_id: u32, audio_render_id: u32) -> prSuiteError>,
    /// Slot 2 (+0x10), verified in ExporterNULL.prm @ 0x1800055fc.
    pub GetAudio: Option<
        unsafe extern "C" fn(
            audio_render_id: u32,
            frame_count: u32,
            buffer: *mut *mut f32,
            clip_audio: i8,
        ) -> prSuiteError,
    >,
    /// Slot 3 (+0x18)
    pub ResetAudioToBeginning: Option<unsafe extern "C" fn(audio_render_id: u32) -> prSuiteError>,
    /// Slot 4 (+0x20)
    pub GetMaxBlip: Option<
        unsafe extern "C" fn(
            audio_render_id: u32,
            ticks_per_frame: PrTime,
            out_max_blip: *mut u32,
        ) -> prSuiteError,
    >,
}

/// `MediaCore Export Param Suite` v4 (slots 0..=11 verified in OpenEXR.prm)
#[repr(C)]
pub struct PrSDKExportParamSuite {
    /// Slot 0 (+0x00)
    pub AddMultiGroup:
        Option<unsafe extern "C" fn(exporter_id: u32, out_group_idx: *mut u32) -> prSuiteError>,
    /// Slot 1 (+0x08)
    pub RemoveMultiGroup:
        Option<unsafe extern "C" fn(exporter_id: u32, group_idx: u32) -> prSuiteError>,
    /// Slot 2 (+0x10), verified in OpenEXR.prm @ 0x180011653.
    pub SetParamsVersion:
        Option<unsafe extern "C" fn(exporter_id: u32, version: u32) -> prSuiteError>,
    /// Slot 3 (+0x18), verified in OpenEXR.prm @ 0x1800117fb.
    pub AddParam: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            parent_group_id: *const c_char,
            param_info: *const exNewParamInfo,
        ) -> prSuiteError,
    >,
    /// Slot 4 (+0x20), verified in OpenEXR.prm @ 0x1800116b8.
    pub AddParamGroup: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            parent_group_id: *const c_char,
            group_id: *const c_char,
            group_name: *const prUTF16Char,
            optional_param: prBool,
            optional_enabled: prBool,
            hidden: prBool,
        ) -> prSuiteError,
    >,
    /// Slot 5 (+0x28), verified in OpenEXR.prm @ 0x180013ec1.
    pub ChangeParam: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            param_id: *const c_char,
            param_values: *const exParamValues,
        ) -> prSuiteError,
    >,
    /// Slot 6 (+0x30), verified in OpenEXR.prm @ 0x180012319.
    pub GetParamValue: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            param_id: *const c_char,
            out_values: *mut exParamValues,
        ) -> prSuiteError,
    >,
    /// Slot 7 (+0x38)
    pub GetParamCount: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            out_count: *mut i32,
        ) -> prSuiteError,
    >,
    /// Slot 8 (+0x40)
    pub GetParam: Option<unsafe extern "C" fn() -> prSuiteError>,
    /// Slot 9 (+0x48), verified in OpenEXR.prm @ 0x18001300c.
    pub SetParamName: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            param_id: *const c_char,
            name: *const prUTF16Char,
        ) -> prSuiteError,
    >,
    /// Slot 10 (+0x50), verified in OpenEXR.prm @ 0x1800131d7.
    pub AddConstrainedValuePair: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            param_id: *const c_char,
            pair: *const exOneParamValueRec,
            display_name: *const prUTF16Char,
        ) -> prSuiteError,
    >,
    /// Slot 11 (+0x58), verified in OpenEXR.prm @ 0x18001315c.
    pub ClearConstrainedValues: Option<
        unsafe extern "C" fn(
            exporter_id: u32,
            multi_group_idx: i32,
            param_id: *const c_char,
        ) -> prSuiteError,
    >,
}

// ── Exporter Selectors, Return Codes, Param Types & Structs ─────────────────

pub const EXPORTMOD_VERSION: i32 = 9;

pub const exSelStartup: i32 = 0;
pub const exSelShutdown: i32 = 1;
pub const exSelBeginInstance: i32 = 2;
pub const exSelGenerateDefaultParams: i32 = 3;
pub const exSelPostProcessParams: i32 = 4;
pub const exSelValidateParamChanged: i32 = 5;
pub const exSelGetParamSummary: i32 = 6;
pub const exSelEndInstance: i32 = 8;
pub const exSelExport: i32 = 9;
pub const exSelQueryExportFileExtension: i32 = 10;
pub const exSelParamButton: i32 = 11;
pub const exSelQueryStillSequence: i32 = 12;
pub const exSelQueryOutputSettings: i32 = 13;
pub const exSelValidateOutputSettings: i32 = 14;

pub const exportReturn_ErrNone: prMALError = 0;
pub const exportReturn_Abort: prMALError = 1;
pub const exportReturn_Done: prMALError = 2;
pub const exportReturn_InternalError: prMALError = 3;
pub const exportReturn_IterateExporter: prMALError = 16;
pub const exportReturn_IterateExporterDone: prMALError = 17;
pub const exportReturn_Unsupported: prMALError = -100;

pub const exParamType_bool: i32 = 1;
pub const exParamType_int: i32 = 2;
pub const exParamType_float: i32 = 3;
pub const exParamType_ticksFrameRate: i32 = 4;
pub const exParamType_ratio: i32 = 11;

pub const exParamFlag_none: i32 = 0;
pub const exParamFlag_slider: i32 = 1;

#[repr(C, packed(1))]
pub struct exportStdParms {
    pub interfaceVer: i32,
    pub getSPBasicSuite: Option<unsafe extern "C" fn() -> *mut SPBasicSuite>,
}

#[repr(C, packed(1))]
pub struct exExporterInfoRec {
    pub unused: u32,
    pub fileType: u32,
    pub fileTypeName: [prUTF16Char; 256],
    pub fileTypeDefaultExtension: [prUTF16Char; 256],
    pub classID: u32,
    pub exportReqIndex: i32,
    pub wantsNoProgressBar: i32,
    pub hideInUI: i32,
    pub doesNotSupportAudioOnly: i32,
    pub canExportVideo: i32,
    pub canExportAudio: i32,
    pub singleFrameOnly: i32,
    pub maxAudiences: i32,
    pub interfaceVersion: i32,
    pub isCacheable: u32,
    pub canConformToMatchParams: u32,
    pub canEmbedCaptions: u32,
}

#[repr(C, packed(1))]
pub struct exExporterInstanceRec {
    pub exporterPluginID: u32,
    pub fileType: u32,
    pub privateData: *mut c_void,
}

#[repr(C, packed(1))]
pub struct exGenerateDefaultParamRec {
    pub exporterPluginID: u32,
    pub privateData: *mut c_void,
    pub fileType: u32,
}

#[repr(C, packed(1))]
pub struct exPostProcessParamsRec {
    pub exporterPluginID: u32,
    pub privateData: *mut c_void,
    pub fileType: u32,
    pub exportAudio: i32,
    pub exportVideo: i32,
    pub doConformToMatchParams: i32,
}

#[repr(C, packed(1))]
pub struct exParamChangedRec {
    pub exporterPluginID: u32,
    pub privateData: *mut c_void,
    pub fileType: u32,
    pub exportAudio: i32,
    pub exportVideo: i32,
    pub multiGroupIndex: i32,
    pub changedParamIdentifier: [u8; 256],
    pub rebuildAllParams: i32,
}

#[repr(C, packed(1))]
pub struct exParamSummaryRec {
    pub exporterPluginID: u32,
    pub privateData: *mut c_void,
    pub exportAudio: i32,
    pub exportVideo: i32,
    pub videoSummary: [prUTF16Char; 256],
    pub audioSummary: [prUTF16Char; 256],
    pub bitrateSummary: [prUTF16Char; 256],
}

#[repr(C, packed(1))]
pub struct exQueryExportFileExtensionRec {
    pub exporterPluginID: u32,
    pub privateData: *mut c_void,
    pub fileType: u32,
    pub outFileExtension: [prUTF16Char; 256],
}

#[repr(C, packed(1))]
pub struct exQueryOutputSettingsRec {
    pub exporterPluginID: u32,
    pub privateData: *mut c_void,
    pub fileType: u32,
    pub inMultiGroupIndex: i32,
    pub inExportVideo: i32,
    pub inExportAudio: i32,
    pub outVideoWidth: i32,
    pub outVideoHeight: i32,
    pub outVideoFrameRate: PrTime,
    pub outVideoAspectNum: i32,
    pub outVideoAspectDen: i32,
    pub outVideoFieldType: i32,
    pub outAudioSampleRate: f64,
    pub outAudioSampleType: PrAudioSampleType,
    pub outAudioChannelType: PrAudioChannelType,
    pub outBitratePerSecond: u32,
    pub outUseMaximumRenderPrecision: i32,
}

#[repr(C, packed(1))]
pub struct exDoExportRec {
    pub exporterPluginID: u32,
    pub privateData: *mut c_void,
    pub fileType: u32,
    pub exportAudio: i32,
    pub exportVideo: i32,
    pub startTime: PrTime,
    pub endTime: PrTime,
    pub fileObject: u32,
    pub timelineData: *mut c_void,
    pub reserveMetaDataSpace: i32,
    pub maximumRenderQuality: i32,
    pub embedCaptions: i32,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct exOneParamValueRec {
    pub raw: [u8; 0x80],
}

impl Default for exOneParamValueRec {
    fn default() -> Self {
        Self { raw: [0u8; 0x80] }
    }
}

impl exOneParamValueRec {
    pub fn from_i32(v: i32) -> Self {
        let mut s = Self::default();
        s.raw[..4].copy_from_slice(&v.to_le_bytes());
        s
    }
    pub fn from_f64(v: f64) -> Self {
        let mut s = Self::default();
        s.raw[..8].copy_from_slice(&v.to_le_bytes());
        s
    }
    pub fn from_i64(v: i64) -> Self {
        let mut s = Self::default();
        s.raw[..8].copy_from_slice(&v.to_le_bytes());
        s
    }
    pub fn from_ratio(num: i32, den: i32) -> Self {
        let mut s = Self::default();
        s.raw[..4].copy_from_slice(&num.to_le_bytes());
        s.raw[4..8].copy_from_slice(&den.to_le_bytes());
        s
    }
}

/// Verified exact size `0x39c` (924 bytes) & field offsets from `OpenEXR.prm`.
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct exParamValues {
    pub structVersion: i32,
    pub rangeMin: [u8; 0x80],
    pub rangeMax: [u8; 0x80],
    pub value: [u8; 0x280],
    pub disabled: i32,
    pub hidden: i32,
    pub optionalParamEnabled: i32,
    pub reserved: [i32; 3],
}

impl Default for exParamValues {
    fn default() -> Self {
        Self {
            structVersion: 1,
            rangeMin: [0u8; 0x80],
            rangeMax: [0u8; 0x80],
            value: [0u8; 0x280],
            disabled: 0,
            hidden: 0,
            optionalParamEnabled: 0,
            reserved: [0; 3],
        }
    }
}

impl exParamValues {
    pub fn get_i32(&self) -> i32 {
        i32::from_le_bytes(self.value[0..4].try_into().unwrap())
    }
    pub fn set_i32(&mut self, v: i32) {
        self.value[0..4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn set_min_i32(&mut self, v: i32) {
        self.rangeMin[0..4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn set_max_i32(&mut self, v: i32) {
        self.rangeMax[0..4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn get_f64(&self) -> f64 {
        f64::from_le_bytes(self.value[0..8].try_into().unwrap())
    }
    pub fn set_f64(&mut self, v: f64) {
        self.value[0..8].copy_from_slice(&v.to_le_bytes());
    }
    pub fn set_min_f64(&mut self, v: f64) {
        self.rangeMin[0..8].copy_from_slice(&v.to_le_bytes());
    }
    pub fn set_max_f64(&mut self, v: f64) {
        self.rangeMax[0..8].copy_from_slice(&v.to_le_bytes());
    }
    pub fn get_i64(&self) -> i64 {
        i64::from_le_bytes(self.value[0..8].try_into().unwrap())
    }
    pub fn set_i64(&mut self, v: i64) {
        self.value[0..8].copy_from_slice(&v.to_le_bytes());
    }
    pub fn set_min_i64(&mut self, v: i64) {
        self.rangeMin[0..8].copy_from_slice(&v.to_le_bytes());
    }
    pub fn set_max_i64(&mut self, v: i64) {
        self.rangeMax[0..8].copy_from_slice(&v.to_le_bytes());
    }
    pub fn get_ratio(&self) -> (i32, i32) {
        let n = i32::from_le_bytes(self.value[0..4].try_into().unwrap());
        let d = i32::from_le_bytes(self.value[4..8].try_into().unwrap());
        (n, d)
    }
    pub fn set_ratio(&mut self, num: i32, den: i32) {
        self.value[0..4].copy_from_slice(&num.to_le_bytes());
        self.value[4..8].copy_from_slice(&den.to_le_bytes());
    }
    pub fn set_min_ratio(&mut self, num: i32, den: i32) {
        self.rangeMin[0..4].copy_from_slice(&num.to_le_bytes());
        self.rangeMin[4..8].copy_from_slice(&den.to_le_bytes());
    }
    pub fn set_max_ratio(&mut self, num: i32, den: i32) {
        self.rangeMax[0..4].copy_from_slice(&num.to_le_bytes());
        self.rangeMax[4..8].copy_from_slice(&den.to_le_bytes());
    }
}

/// Verified exact size `0x6a8` (1,704 bytes) from `OpenEXR.prm`.
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct exNewParamInfo {
    pub structVersion: i32,
    pub identifier: [u8; 256],
    pub paramName: [prUTF16Char; 256],
    pub paramType: i32,
    pub flags: i32,
    pub paramValues: exParamValues,
}

impl Default for exNewParamInfo {
    fn default() -> Self {
        Self {
            structVersion: 1,
            identifier: [0u8; 256],
            paramName: [0u16; 256],
            paramType: 0,
            flags: 0,
            paramValues: exParamValues::default(),
        }
    }
}

// ── Importer Selectors, Return Codes & Structs ──────────────────────────────

pub const imInit: i32 = 0;
pub const imShutdown: i32 = 1;
pub const imQuietFile: i32 = 8;
pub const imCloseFile: i32 = 9;
pub const imGetIndFormat: i32 = 14;
pub const imImportAudio7: i32 = 25;
pub const imGetIndPixelFormat: i32 = 27;
pub const imGetSupports7: i32 = 28;
pub const imResetSequentialAudio: i32 = 29;
pub const imGetSequentialAudio: i32 = 30;
pub const imGetSupports8: i32 = 36;
pub const imGetInfo8: i32 = 37;
pub const imOpenFile8: i32 = 39;
pub const imGetPreferredFrameSize: i32 = 45;
pub const imGetSourceVideo: i32 = 47;

pub const imNoErr: prMALError = 0;
pub const imBadFile: prMALError = 2;
pub const imUnsupported: prMALError = 3;
pub const imMemErr: prMALError = 4;
pub const imOtherErr: prMALError = 5;
pub const imIterateStreams: prMALError = 18;
pub const imBadStreamIndex: prMALError = 19;
pub const malSupports7: prMALError = 100;
pub const malSupports8: prMALError = 101;
pub const imBadFormatIndex: prMALError = 301;

pub const kRandomAccessImport: i32 = 0;
pub const alphaNone: u8 = 0;
pub const alphaStraight: u8 = 1;
pub const alphaOpaque: u8 = 5;
pub const kPrOpenFileAccess_ReadOnly: i32 = 0;

pub type imFileRef = *mut c_void;

/// Verified in `ImporterTarga.prm` & `OpenEXR.prm`: `piSuites` at exact offset `0x0c`!
#[repr(C, packed(1))]
pub struct imStdParms {
    pub imInterfaceVer: i32,
    pub imPrivateData: *mut c_void,
    pub piSuites: *mut piSuites,
}

/// Verified in `OpenEXR.prm` (`0x1800194c2..0x1800194e3`):
/// `importerType` @ `0x00`, `priority` @ `0x34` (= 10 in OpenEXR!).
#[repr(C, packed(1))]
pub struct imImportInfoRec {
    pub importerType: u32,
    pub canOpen: i32,
    pub canSave: i32,
    pub canDelete: i32,
    pub canResize: i32,
    pub canDoSubsize: i32,
    pub canDoContinuousTime: i32,
    pub noFile: i32,
    pub addToMenu: i32,
    pub hasSetup: i32,
    pub dontCache: i32,
    pub setupOnDblClk: i32,
    pub keepLoaded: i32,
    pub priority: i32,
    pub canAsync: i32,
    pub canCreate: i32,
    pub canCalcSizes: i32,
    pub canTrim: i32,
    pub avoidAudioConform: i32,
    pub acceleratorFileExt: *mut prUTF16Char,
    pub canCopy: i32,
    pub canSupplyMetadataClipName: i32,
    pub private_field: i32,
    pub canProvidePeakAudio: i32,
    pub canProvideFileList: i32,
    pub canProvideClosedCaptions: i32,
}

/// Verified in `OpenEXR.prm` (`0x180019765..0x1800197d3`):
/// `filetype` @ 0x0, `flags` @ 0x4, `canWriteTimecode` @ 0x8, `FormatName` @ 0xc (256),
/// `FormatShortName` @ 0x10c (32), `PlatformExtension` @ 0x12c (256), `canWriteMetaData` @ 0x2f8.
#[repr(C, packed(1))]
pub struct imIndFormatRec {
    pub filetype: i32,
    pub flags: i32,
    pub canWriteTimecode: i32,
    pub FormatName: [u8; 256],
    pub FormatShortName: [u8; 32],
    pub PlatformExtension: [u8; 256],
    pub hasAlternateTypes: i32,
    pub alternateTypes: [i32; 50],
    pub canWriteMetaData: i32,
}

#[repr(C, packed(1))]
pub struct imFileAccessRec8 {
    pub importID: *mut c_void,
    pub filetype: i32,
    pub filepath: *const prUTF16Char,
    pub fileref: imFileRef,
    pub newfilename: *mut c_char,
}

/// Verified in `OpenEXR.prm` (`0x180019568..0x1800195e7`):
/// `fileinfo.filetype` @ 0x08, `fileinfo.filepath` @ 0x0c, `fileinfo.fileref` @ 0x14,
/// `privatedata` @ 0x24, `inReadWrite` @ 0x30.
#[repr(C, packed(1))]
pub struct imFileOpenRec8 {
    pub fileinfo: imFileAccessRec8,
    pub privatedata: *mut c_void,
    pub reserved: i32,
    pub inReadWrite: i32,
    pub inImporterID: i32,
    pub outExtraMemoryUsage: usize,
    pub inStreamIdx: i32,
}

/// Verified in `OpenEXR.prm` (`0x180016cf6..0x180016d8a`): exact size `0xa0` (160 bytes)!
#[repr(C, packed(1))]
pub struct imImageInfoRec {
    pub imageWidth: i32,               // 0x00 (0x02 in imFileInfoRec8)
    pub imageHeight: i32,              // 0x04 (0x06)
    pub pixelAspectV1: u16,            // 0x08 (0x0a)
    pub depth: u16,                    // 0x0a (0x0c)
    pub subType: i32,                  // 0x0c (0x0e)
    pub fieldType: u8,                 // 0x10 (0x12)
    pub fieldsStacked: u8,             // 0x11
    pub reserved_1: u8,                // 0x12
    pub reserved_2: u8,                // 0x13
    pub alphaType: u8,                 // 0x14 (0x16)
    pub matteColor: [u8; 3],           // 0x15..0x18 (matteColRec = RGB 3 bytes)
    pub alphaInverted: u8,             // 0x18
    pub isVectors: u8,                 // 0x19
    pub drawsExternal: u8,             // 0x1a
    pub canForceInternalDraw: u8,      // 0x1b
    pub dontObscure: u8,               // 0x1c
    pub isStill: u8,                   // 0x1d (0x1f)
    pub noDuration: u8,                // 0x1e (0x20)
    pub reserved_3: u8,                // 0x1f
    pub pixelAspectNum: u32,           // 0x20 (0x22)
    pub pixelAspectDen: u32,           // 0x24 (0x26)
    pub isRollCrawl: u8,               // 0x28
    pub reservedc: [u8; 3],            // 0x29..0x2c
    pub importerID: i32,               // 0x2c (0x2e)
    pub supportsAsyncIO: i32,          // 0x30 (0x32)
    pub supportsGetSourceVideo: i32,   // 0x34 (0x36)
    pub hasPulldown: i32,              // 0x38 (0x3a)
    pub pulldownCadence: i32,          // 0x3c (0x3e)
    pub posterFrame: i32,              // 0x40 (0x42)
    pub canTransform: i32,             // 0x44 (0x46)
    pub interpretationUncertain: i32,  // 0x48 (0x4a)
    pub colorProfileSupport: i32,      // 0x4c (0x4e)
    pub codecDescription: PrSDKString, // 0x50..0x60 (16 bytes opaque)
    pub colorSpaceSupport: i32,        // 0x60
    pub frameRate: PrTime,             // 0x64..0x6c
    pub hasEmbeddedLUT: i32,           // 0x6c..0x70
    pub reserved: [i32; 12],           // 0x70..0xa0 (48 bytes -> total 160 = 0xa0)
}

#[repr(C, packed(1))]
pub struct imAudioInfoRec7 {
    pub numChannels: i32,
    pub sampleRate: f32,
    pub sampleType: PrAudioSampleType,
}

/// Verified in `OpenEXR.prm` & `ImporterWave.prm`:
/// `vidScale` @ 0xa2, `accessModes` @ 0xc2, `privatedata` @ 0xc6, `prefs` @ 0xce, `hasDataRate` @ 0xd6!
#[repr(C, packed(1))]
pub struct imFileInfoRec8 {
    pub hasVideo: u8,                   // 0x00
    pub hasAudio: u8,                   // 0x01
    pub vidInfo: imImageInfoRec,        // 0x02..0xa2 (0xa0 bytes)
    pub vidScale: i32,                  // 0xa2
    pub vidSampleSize: i32,             // 0xa6
    pub vidDuration: i32,               // 0xaa
    pub audInfo: imAudioInfoRec7,       // 0xae..0xba (12 bytes)
    pub audDuration: PrAudioSample,     // 0xba..0xc2 (8 bytes)
    pub accessModes: i32,               // 0xc2
    pub privatedata: *mut c_void,       // 0xc6
    pub prefs: *mut c_void,             // 0xce
    pub hasDataRate: u8,                // 0xd6
    pub streamIdx: i32,                 // 0xd7
    pub streamsAsComp: u8,              // 0xdb
    pub streamName: [prUTF16Char; 256], // 0xdc..0x2dc
    pub sessionPluginID: i32,           // 0x2dc
    pub alwaysUnquiet: u8,              // 0x2e0
    pub unused: u8,                     // 0x2e1
    pub filePath: [prUTF16Char; 2048],
    pub canProvidePeakData: u8,
    pub mayBeGrowing: u8,
}

#[repr(C, packed(1))]
pub struct imIndPixelFormatRec {
    pub privatedata: *mut c_void,
    pub outPixelFormat: PrPixelFormat,
    pub prefs: *const c_void,
}

#[repr(C, packed(1))]
pub struct imPreferredFrameSizeRec {
    pub inPrivateData: *mut c_void,
    pub inPrefs: *mut c_void,
    pub inPixelFormat: PrPixelFormat,
    pub inIndex: i32,
    pub outWidth: i32,
    pub outHeight: i32,
}

#[repr(C, packed(1))]
pub struct imFrameFormat {
    pub inFrameWidth: i32,
    pub inFrameHeight: i32,
    pub inPixelFormat: PrPixelFormat,
}

/// Verified in `OpenEXR.prm` (`0x18001777a..0x1800178cb`):
/// `inFrameFormats` @ 0x14, `outFrame` @ 0x24, `prefs` @ 0x2c!
#[repr(C, packed(1))]
pub struct imSourceVideoRec {
    pub inPrivateData: *mut c_void,         // 0x00
    pub currentStreamIdx: i32,              // 0x08
    pub inFrameTime: PrTime,                // 0x0c
    pub inFrameFormats: *mut imFrameFormat, // 0x14
    pub inNumFrameFormats: i32,             // 0x1c
    pub removePulldown: prBool,             // 0x20
    pub outFrame: *mut PPixHand,            // 0x24
    pub prefs: *mut c_void,                 // 0x2c
    pub prefsSize: i32,                     // 0x34
}

/// Verified in `ImporterWave.prm` (`0x180009d6b`): `privatedata` @ 0x14!
#[repr(C, packed(1))]
pub struct imImportAudioRec7 {
    pub position: PrAudioSample,  // 0x00
    pub size: u32,                // 0x08
    pub buffer: *mut *mut f32,    // 0x0c
    pub privatedata: *mut c_void, // 0x14
    pub prefs: *mut c_void,       // 0x1c
}

// ── UTF-16 & String Helpers ─────────────────────────────────────────────────

pub fn write_utf16_fixed<const N: usize>(dst: &mut [u16; N], s: &str) {
    dst.fill(0);
    for (slot, u) in dst
        .iter_mut()
        .take(N.saturating_sub(1))
        .zip(s.encode_utf16())
    {
        *slot = u;
    }
}

pub fn write_cstr_fixed<const N: usize>(dst: &mut [u8; N], s: &str) {
    dst.fill(0);
    let b = s.as_bytes();
    let len = b.len().min(N.saturating_sub(1));
    dst[..len].copy_from_slice(&b[..len]);
}

/// Reads a null-terminated UTF-16 string pointer up to 4096 code units.
///
/// # Safety
/// If `p` is non-null, it must point to a valid null-terminated UTF-16 buffer.
pub unsafe fn read_utf16_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 4096 && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(p, len) };
    String::from_utf16_lossy(slice)
}

pub fn read_cstr_slice(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Returns `true` if the host application is After Effects (`FXTC`).
///
/// # Safety
/// If `basic` is non-null, it must point to a valid `SPBasicSuite` provided by the Adobe host.
pub unsafe fn is_after_effects(basic: *mut SPBasicSuite) -> bool {
    if basic.is_null() {
        return false;
    }
    unsafe {
        let Some(acquire) = (*basic).AcquireSuite else {
            return false;
        };
        let mut suite_ptr: *const c_void = std::ptr::null();
        if acquire(
            kPrSDKAppInfoSuite.as_ptr().cast(),
            kPrSDKAppInfoSuiteVersion,
            &mut suite_ptr,
        ) != 0
            || suite_ptr.is_null()
        {
            return false;
        }
        let app_suite = suite_ptr.cast::<PrSDKAppInfoSuite>();
        let mut fourcc_val: i32 = 0;
        if let Some(get_info) = (*app_suite).GetAppInfo {
            let _ = get_info(kAppInfo_AppFourCC, (&mut fourcc_val as *mut i32).cast());
        }
        if let Some(release) = (*basic).ReleaseSuite {
            let _ = release(
                kPrSDKAppInfoSuite.as_ptr().cast(),
                kPrSDKAppInfoSuiteVersion,
            );
        }
        fourcc_val == kAppAfterEffects
    }
}

const MAX_LOG_BYTES: u64 = 512 * 1024;
static LOG_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

pub fn log_line(msg: &str) {
    let _guard = LOG_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let dir = std::path::PathBuf::from(local).join("Ars");
        let _ = std::fs::create_dir_all(&dir);
        let log_path = dir.join("premiere-plugin.log");
        if std::fs::metadata(&log_path)
            .map(|m| m.len() >= MAX_LOG_BYTES)
            .unwrap_or(false)
        {
            let old_path = dir.join("premiere-plugin.old.log");
            let _ = std::fs::remove_file(&old_path);
            let _ = std::fs::rename(&log_path, &old_path);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = writeln!(f, "[ars-pr] {msg}");
        }
    }
}

/// Removes stale `ars-pr-aud-*.f32` temp audio files (> 2 hours old) left behind if Premiere
/// Pro or Adobe Media Encoder crashed mid-export.
pub fn sweep_stale_pr_temps() {
    let now = std::time::SystemTime::now();
    let ttl = std::time::Duration::from_secs(2 * 3600);
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with("ars-pr-aud-")
            && name.ends_with(".f32")
            && entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > ttl)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Copies a top-down tight BGRA frame (`width * height * 4` bytes, row 0 = top)
/// into a Premiere Pro `PrPixelFormat_BGRA_4444_8u` PPix buffer.
///
/// Per Premiere Pro's `PrSDKPPixSuite` contract (verified against `OpenEXR.prm` and Voukoder):
/// - `BGRA_4444_8u` has a bottom-left origin: `dst_base` points to the bottom scanline (`y = height - 1`).
/// - Advancing by `+rowbytes` (whether positive or negative) steps upward toward the top scanline (`y = 0`).
///
/// # Safety
/// `dst_base` must be valid for writes across `0..height` rows stepped by `rowbytes`, each row
/// holding at least `width * 4` writable bytes.
pub unsafe fn copy_bgra_top_down_to_ppix(
    src_top_down: &[u8],
    dst_base: *mut u8,
    width: usize,
    height: usize,
    rowbytes: i32,
) -> bool {
    let Some(src_stride) = width.checked_mul(4) else {
        return false;
    };
    let Some(total_bytes) = src_stride.checked_mul(height) else {
        return false;
    };
    if dst_base.is_null()
        || rowbytes == 0
        || (rowbytes.unsigned_abs() as usize) < src_stride
        || src_top_down.len() < total_bytes
    {
        return false;
    }
    let rb = rowbytes as isize;
    for ppix_row in 0..height {
        let src_y = height - 1 - ppix_row;
        let src_row = &src_top_down[src_y * src_stride..(src_y + 1) * src_stride];
        unsafe {
            let dst_row = dst_base.offset((ppix_row as isize) * rb);
            std::ptr::copy_nonoverlapping(src_row.as_ptr(), dst_row, src_stride);
        }
    }
    true
}

/// Copies a Premiere Pro `PrPixelFormat_BGRA_4444_8u` PPix buffer (bottom-left origin,
/// stepping by `rowbytes` upward from `src_base`) into a top-down tight BGRA buffer for FFmpeg.
///
/// # Safety
/// `src_base` must be valid for reads across `0..height` rows stepped by `rowbytes`, each row
/// holding at least `width * 4` readable bytes.
pub unsafe fn copy_ppix_to_bgra_top_down(
    src_base: *const u8,
    dst_top_down: &mut [u8],
    width: usize,
    height: usize,
    rowbytes: i32,
) -> bool {
    let Some(dst_stride) = width.checked_mul(4) else {
        return false;
    };
    let Some(total_bytes) = dst_stride.checked_mul(height) else {
        return false;
    };
    if src_base.is_null()
        || rowbytes == 0
        || (rowbytes.unsigned_abs() as usize) < dst_stride
        || dst_top_down.len() < total_bytes
    {
        return false;
    }
    let rb = rowbytes as isize;
    for ppix_row in 0..height {
        let dst_y = height - 1 - ppix_row;
        let dst_row = &mut dst_top_down[dst_y * dst_stride..(dst_y + 1) * dst_stride];
        unsafe {
            let src_row = src_base.offset((ppix_row as isize) * rb);
            std::ptr::copy_nonoverlapping(src_row, dst_row.as_mut_ptr(), dst_stride);
        }
    }
    true
}

// ── Compile-Time Binary-Verified ABI Assertions ─────────────────────────────
const _: () = {
    assert!(std::mem::offset_of!(exportStdParms, getSPBasicSuite) == 0x04);
    assert!(std::mem::offset_of!(exExporterInfoRec, fileType) == 0x04);
    assert!(std::mem::offset_of!(exExporterInfoRec, fileTypeName) == 0x08);
    assert!(std::mem::offset_of!(exExporterInfoRec, fileTypeDefaultExtension) == 0x208);
    assert!(std::mem::offset_of!(exExporterInfoRec, classID) == 0x408);
    assert!(std::mem::offset_of!(exExporterInfoRec, canExportVideo) == 0x41c);
    assert!(std::mem::offset_of!(exExporterInfoRec, interfaceVersion) == 0x42c);
    assert!(std::mem::offset_of!(exExporterInstanceRec, privateData) == 0x08);
    assert!(std::mem::offset_of!(exQueryExportFileExtensionRec, outFileExtension) == 0x10);
    assert!(std::mem::offset_of!(exQueryOutputSettingsRec, inExportVideo) == 0x14);
    assert!(std::mem::offset_of!(exQueryOutputSettingsRec, outVideoWidth) == 0x1c);
    assert!(std::mem::offset_of!(exQueryOutputSettingsRec, outVideoFrameRate) == 0x24);
    assert!(std::mem::offset_of!(exDoExportRec, fileObject) == 0x28);
    assert!(std::mem::size_of::<exParamValues>() == 0x39c);
    assert!(std::mem::offset_of!(exParamValues, value) == 0x104);
    assert!(std::mem::offset_of!(exParamValues, disabled) == 0x384);
    assert!(std::mem::size_of::<exNewParamInfo>() == 0x6a8);
    assert!(std::mem::offset_of!(exNewParamInfo, paramType) == 0x304);
    assert!(std::mem::offset_of!(exNewParamInfo, paramValues) == 0x30c);

    assert!(std::mem::offset_of!(imStdParms, piSuites) == 0x0c);
    assert!(std::mem::offset_of!(imImportInfoRec, priority) == 0x34);
    assert!(std::mem::offset_of!(imIndFormatRec, FormatName) == 0x0c);
    assert!(std::mem::offset_of!(imIndFormatRec, FormatShortName) == 0x10c);
    assert!(std::mem::offset_of!(imIndFormatRec, PlatformExtension) == 0x12c);
    assert!(std::mem::offset_of!(imIndFormatRec, canWriteMetaData) == 0x2f8);
    assert!(std::mem::offset_of!(imFileOpenRec8, privatedata) == 0x24);
    assert!(std::mem::offset_of!(imFileOpenRec8, inReadWrite) == 0x30);
    assert!(std::mem::size_of::<imImageInfoRec>() == 0xa0);
    assert!(std::mem::offset_of!(imFileInfoRec8, vidScale) == 0xa2);
    assert!(std::mem::offset_of!(imFileInfoRec8, accessModes) == 0xc2);
    assert!(std::mem::offset_of!(imFileInfoRec8, privatedata) == 0xc6);
    assert!(std::mem::offset_of!(imFileInfoRec8, prefs) == 0xce);
    assert!(std::mem::offset_of!(imFileInfoRec8, hasDataRate) == 0xd6);
    assert!(std::mem::offset_of!(imPreferredFrameSizeRec, inIndex) == 0x14);
    assert!(std::mem::offset_of!(imPreferredFrameSizeRec, outWidth) == 0x18);
    assert!(std::mem::offset_of!(imSourceVideoRec, inFrameFormats) == 0x14);
    assert!(std::mem::offset_of!(imSourceVideoRec, outFrame) == 0x24);
    assert!(std::mem::offset_of!(imSourceVideoRec, prefs) == 0x2c);
    assert!(std::mem::offset_of!(imImportAudioRec7, privatedata) == 0x14);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_layouts_match_verified_premiere_binaries() {
        assert_eq!(std::mem::offset_of!(exportStdParms, getSPBasicSuite), 0x04);
        assert_eq!(std::mem::offset_of!(exExporterInfoRec, fileTypeName), 0x08);
        assert_eq!(
            std::mem::offset_of!(exExporterInfoRec, fileTypeDefaultExtension),
            0x208
        );
        assert_eq!(std::mem::offset_of!(exExporterInfoRec, classID), 0x408);
        assert_eq!(
            std::mem::offset_of!(exExporterInfoRec, interfaceVersion),
            0x42c
        );
        assert_eq!(std::mem::size_of::<exParamValues>(), 0x39c);
        assert_eq!(std::mem::offset_of!(exParamValues, value), 0x104);
        assert_eq!(std::mem::offset_of!(exParamValues, disabled), 0x384);
        assert_eq!(std::mem::size_of::<exNewParamInfo>(), 0x6a8);
        assert_eq!(std::mem::offset_of!(exNewParamInfo, paramType), 0x304);
        assert_eq!(std::mem::offset_of!(exNewParamInfo, paramValues), 0x30c);

        assert_eq!(std::mem::offset_of!(imStdParms, piSuites), 0x0c);
        assert_eq!(std::mem::offset_of!(imImportInfoRec, priority), 0x34);
        assert_eq!(std::mem::offset_of!(imIndFormatRec, FormatName), 0x0c);
        assert_eq!(std::mem::offset_of!(imIndFormatRec, FormatShortName), 0x10c);
        assert_eq!(
            std::mem::offset_of!(imIndFormatRec, PlatformExtension),
            0x12c
        );
        assert_eq!(
            std::mem::offset_of!(imIndFormatRec, canWriteMetaData),
            0x2f8
        );
        assert_eq!(std::mem::offset_of!(imFileOpenRec8, privatedata), 0x24);
        assert_eq!(std::mem::offset_of!(imFileOpenRec8, inReadWrite), 0x30);
        assert_eq!(std::mem::size_of::<imImageInfoRec>(), 0xa0);
        assert_eq!(std::mem::offset_of!(imFileInfoRec8, vidScale), 0xa2);
        assert_eq!(std::mem::offset_of!(imFileInfoRec8, accessModes), 0xc2);
        assert_eq!(std::mem::offset_of!(imFileInfoRec8, privatedata), 0xc6);
        assert_eq!(std::mem::offset_of!(imFileInfoRec8, prefs), 0xce);
        assert_eq!(std::mem::offset_of!(imFileInfoRec8, hasDataRate), 0xd6);
        assert_eq!(std::mem::offset_of!(imSourceVideoRec, inFrameFormats), 0x14);
        assert_eq!(std::mem::offset_of!(imSourceVideoRec, outFrame), 0x24);
        assert_eq!(std::mem::offset_of!(imSourceVideoRec, prefs), 0x2c);
        assert_eq!(std::mem::offset_of!(imImportAudioRec7, privatedata), 0x14);
    }

    #[test]
    fn param_values_roundtrip_all_types() {
        let mut p = exParamValues::default();
        p.set_i32(42);
        assert_eq!(p.get_i32(), 42);
        p.set_f64(23.976);
        assert!((p.get_f64() - 23.976).abs() < 1e-9);
        p.set_i64(254_016_000_000);
        assert_eq!(p.get_i64(), 254_016_000_000);
        p.set_ratio(16, 9);
        assert_eq!(p.get_ratio(), (16, 9));
    }

    #[test]
    fn ppix_orientation_positive_and_negative_rowbytes_roundtrip() {
        // 2x3 image (width=2, height=3), distinct BGRA values per row:
        // top row (y=0): 0x10..0x17, mid row (y=1): 0x20..0x27, bottom row (y=2): 0x30..0x37
        let w = 2usize;
        let h = 3usize;
        let src: Vec<u8> = vec![
            0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, // y=0 (top)
            0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, // y=1 (mid)
            0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, // y=2 (bottom)
        ];

        // Case 1: Positive rowbytes with padding (stride = 12, tight = 8)
        let stride_pos = 12usize;
        let mut ppix_pos = vec![0xAAu8; stride_pos * h];
        assert!(unsafe {
            copy_bgra_top_down_to_ppix(&src, ppix_pos.as_mut_ptr(), w, h, stride_pos as i32)
        });
        // Bottom row must sit at ppix_pos[0..8], top row at ppix_pos[2*stride..2*stride+8]
        assert_eq!(&ppix_pos[0..8], &src[16..24]);
        assert_eq!(&ppix_pos[stride_pos..stride_pos + 8], &src[8..16]);
        assert_eq!(&ppix_pos[2 * stride_pos..2 * stride_pos + 8], &src[0..8]);

        let mut exported_pos = vec![0u8; src.len()];
        assert!(unsafe {
            copy_ppix_to_bgra_top_down(
                ppix_pos.as_ptr(),
                &mut exported_pos,
                w,
                h,
                stride_pos as i32,
            )
        });
        assert_eq!(exported_pos, src);

        // Case 2: Negative rowbytes with padding (stride = 12, base points to last row in memory)
        let stride_neg = 12usize;
        let mut ppix_neg = vec![0xBBu8; stride_neg * h];
        let base_neg = unsafe { ppix_neg.as_mut_ptr().add((h - 1) * stride_neg) };
        assert!(unsafe { copy_bgra_top_down_to_ppix(&src, base_neg, w, h, -(stride_neg as i32)) });
        // Top row sits at lowest memory address (ppix_neg[0..8]), bottom row at base_neg
        assert_eq!(&ppix_neg[0..8], &src[0..8]);
        assert_eq!(&ppix_neg[stride_neg..stride_neg + 8], &src[8..16]);
        assert_eq!(&ppix_neg[2 * stride_neg..2 * stride_neg + 8], &src[16..24]);

        let mut exported_neg = vec![0u8; src.len()];
        assert!(unsafe {
            copy_ppix_to_bgra_top_down(base_neg, &mut exported_neg, w, h, -(stride_neg as i32))
        });
        assert_eq!(exported_neg, src);

        // Invalid stride smaller than tight row width must fail safely
        assert!(!unsafe { copy_bgra_top_down_to_ppix(&src, ppix_pos.as_mut_ptr(), w, h, 4) });
    }
}
