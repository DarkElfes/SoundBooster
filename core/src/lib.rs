//! Shared between the APO plugin, the service and the tray app.

pub mod dsp;
pub mod shared;

use windows_core::GUID;

/// CLSID of our APO (Audio Processing Object).
pub const APO_CLSID: GUID = GUID::from_u128(0x59fc823c_cc25_43be_973d_fa49da34548a);
pub const APO_CLSID_STR: &str = "{59FC823C-CC25-43BE-973D-FA49DA34548A}";

pub const APP_NAME: &str = "Sound Booster";
pub const SERVICE_NAME: &str = "SoundBoosterSvc";
pub const APO_DLL_NAME: &str = "SoundBoosterApo.dll";
pub const APP_EXE_NAME: &str = "SoundBooster.exe";
/// HKLM key with installation info and backups.
pub const HKLM_KEY: &str = r"SOFTWARE\SoundBooster";

/// Indices of diagnostic counters in `Params::diag` (filled by the APO in audiodg.exe).
pub mod diag {
    pub const GET_CLASS_OBJECT: usize = 0;
    pub const CREATE_INSTANCE: usize = 1;
    pub const INITIALIZE: usize = 2;
    pub const IN_FORMAT_CALLS: usize = 3;
    pub const IN_FORMAT_REJECTS: usize = 4;
    pub const OUT_FORMAT_CALLS: usize = 5;
    pub const OUT_FORMAT_REJECTS: usize = 6;
    pub const LOCK_CALLS: usize = 7;
    pub const LOCK_FAILS: usize = 8;
    pub const REG_PROPS: usize = 9;
    /// Last rejected format: wFormatTag | (bits << 16)
    pub const LAST_REJECT_TAG: usize = 10;
    /// Last rejected format: channels | (rate << 8)
    pub const LAST_REJECT_CH_RATE: usize = 11;
    /// PID of the process that loaded the DLL (audiodg.exe)
    pub const HOST_PID: usize = 12;
    pub const UNLOCK_CALLS: usize = 13;
    /// Last LockForProcess: channels | bits<<8 | float<<16 | num_in<<20 | num_out<<24 | relock<<28
    pub const LAST_LOCK: usize = 14;

    pub const NAMES: [&str; 15] = [
        "DllGetClassObject", "CreateInstance", "Initialize", "IsInputFormatSupported",
        "  rejected", "IsOutputFormatSupported", "  rejected", "LockForProcess", "  failed",
        "GetRegistrationProperties", "last reject tag|bits<<16", "last reject ch|rate<<8",
        "host PID", "UnlockForProcess", "last lock ch|bits<<8|float<<16",
    ];
}

/// APO log folder (writable by audiodg.exe).
pub const LOG_DIR: &str = r"C:\ProgramData\SoundBooster";
