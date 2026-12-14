//! Спільна пам'ять `Global\SoundBooster.Params.v1` між трей-програмою (користувач),
//! службою (SYSTEM) та APO всередині audiodg.exe (LOCAL SERVICE).

use crate::dsp::Params;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Memory::*;

const NAME: PCWSTR = w!("Global\\SoundBooster.Params.v1");
/// Доступ на читання/запис для всіх (включно з LOCAL SERVICE) + низька мітка цілісності,
/// щоб звичайна (не адмінська) програма могла змінювати рівень.
const SDDL: PCWSTR = w!("D:(A;;GA;;;WD)(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;BA)S:(ML;;NW;;;LW)");

pub struct SharedParams {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

// Вміст — лише атомарні змінні.
unsafe impl Send for SharedParams {}
unsafe impl Sync for SharedParams {}

impl SharedParams {
    /// Створює (або відкриває наявну) спільну пам'ять. Потрібен SeCreateGlobalPrivilege —
    /// він є в служб (SYSTEM, LOCAL SERVICE) і в адміністраторів.
    pub fn create_or_open() -> windows::core::Result<Self> {
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(SDDL, SDDL_REVISION_1, &mut sd, None)?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let size = std::mem::size_of::<Params>() as u32;
            let res = CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&sa), PAGE_READWRITE, 0, size, NAME);
            let _ = LocalFree(HLOCAL(sd.0));
            Self::map(res?)
        }
    }

    /// Лише відкриває наявну (для трей-програми без прав адміністратора).
    pub fn open() -> windows::core::Result<Self> {
        unsafe {
            let h = OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, NAME)?;
            Self::map(h)
        }
    }

    unsafe fn map(handle: HANDLE) -> windows::core::Result<Self> {
        let view = MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, std::mem::size_of::<Params>());
        if view.Value.is_null() {
            let err = windows::core::Error::from_win32();
            let _ = CloseHandle(handle);
            return Err(err);
        }
        Ok(Self { handle, view })
    }

    pub fn params(&self) -> &Params {
        // нульова сторінка = коректні значення за замовчуванням (див. Params)
        unsafe { &*(self.view.Value as *const Params) }
    }

    /// Робить відображення вічним (для APO: DLL живе до кінця процесу).
    pub fn leak(self) -> &'static Params {
        let p = self.view.Value as *const Params;
        std::mem::forget(self);
        unsafe { &*p }
    }
}

impl Drop for SharedParams {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}
