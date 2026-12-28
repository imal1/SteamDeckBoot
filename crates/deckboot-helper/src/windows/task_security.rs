//! The SYSTEM task must never execute a helper from a user-writable installation tree.

use std::fs::{self, File};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    INHERIT_ONLY_ACE, IsValidAcl, IsWellKnownSid, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
    WinBuiltinAdministratorsSid, WinBuiltinUsersSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS,
    FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_SHARE_NONE,
    GetFileInformationByHandle,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
use windows::Win32::UI::Shell::{FOLDERID_ProgramData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows_core::{PCWSTR, Result as WinResult, w};

use crate::model::HelperError;
use crate::windows_logic::to_wide_nul;

// Users can traverse to the launcher and request UAC. They cannot modify it or its directory.
const DIRECTORY_ACL: PCWSTR = w!("O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;FX;;;BU)");
const FILE_ACL: PCWSTR = w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFX;;;BU)");

fn denied(path: &Path, reason: impl std::fmt::Display) -> HelperError {
    HelperError::ServiceIo {
        detail: format!("cannot secure '{}': {reason}", path.display()),
    }
}

pub(super) fn program_data() -> Result<String, HelperError> {
    // SAFETY: The shell returns an owned NUL-terminated known-folder path.
    let path = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None) }
        .map_err(|e| denied(Path::new("ProgramData"), e))?;
    // SAFETY: Read before freeing the allocation returned by SHGetKnownFolderPath.
    let result = unsafe { path.to_string() };
    unsafe { CoTaskMemFree(Some(path.0.cast())) };
    result.map_err(|e| denied(Path::new("ProgramData"), e))
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: Both Win32 descriptor constructors below return LocalAlloc-managed buffers.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

impl Descriptor {
    fn from_sddl(sddl: PCWSTR) -> WinResult<Self> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: Only constant NUL-terminated SDDL strings are passed here.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?
        };
        Ok(Self(descriptor))
    }

    fn read(path: &[u16]) -> WinResult<Self> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: The path is NUL-terminated, and the output descriptor owns its SID and DACL.
        unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(path.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                &mut descriptor,
            )
            .ok()?
        };
        Ok(Self(descriptor))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }

    fn private_access(&self, directory: bool) -> WinResult<bool> {
        let mut owner = PSID::default();
        let mut acl = std::ptr::null_mut();
        let mut present = false.into();
        let mut defaulted = false.into();
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: All returned pointers borrow this live descriptor. Check the ACL, ACE type
        // and size before reading each embedded SID.
        unsafe {
            GetSecurityDescriptorOwner(self.0, &mut owner, &mut defaulted)?;
            GetSecurityDescriptorControl(self.0, &mut control, &mut revision)?;
            GetSecurityDescriptorDacl(self.0, &mut present, &mut acl, &mut defaulted)?;
            if owner.is_invalid()
                || !(IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
                    || IsWellKnownSid(owner, WinLocalSystemSid).as_bool())
                || control & SE_DACL_PROTECTED.0 == 0
                || !present.as_bool()
                || acl.is_null()
                || !IsValidAcl(acl).as_bool()
            {
                return Ok(false);
            }
            let mut admins = false;
            let mut system = false;
            let inherit = OBJECT_INHERIT_ACE.0 | CONTAINER_INHERIT_ACE.0;
            for i in 0..u32::from((*acl).AceCount) {
                let mut raw = std::ptr::null_mut();
                GetAce(acl, i, &mut raw)?;
                let header = &*raw.cast::<ACE_HEADER>();
                if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE
                    || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>()
                    || u32::from(header.AceFlags) & INHERIT_ONLY_ACE.0 != 0
                {
                    return Ok(false);
                }
                let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
                let sid = PSID((&raw mut (*ace).SidStart).cast());
                if IsWellKnownSid(sid, WinBuiltinUsersSid).as_bool() {
                    let allowed = if directory {
                        FILE_GENERIC_EXECUTE.0
                    } else {
                        FILE_GENERIC_EXECUTE.0 | FILE_GENERIC_READ.0
                    };
                    if (*ace).Mask & !allowed != 0 || u32::from(header.AceFlags) & inherit != 0 {
                        return Ok(false);
                    }
                    continue;
                }
                if (*ace).Mask != FILE_ALL_ACCESS.0
                    || (directory && u32::from(header.AceFlags) & inherit != inherit)
                {
                    return Ok(false);
                }
                if IsWellKnownSid(sid, WinBuiltinAdministratorsSid).as_bool() {
                    admins = true;
                } else if IsWellKnownSid(sid, WinLocalSystemSid).as_bool() {
                    system = true;
                } else {
                    return Ok(false);
                }
            }
            Ok(admins && system)
        }
    }
}

pub(super) fn verify(path: &Path, directory: bool, required: bool) -> Result<(), HelperError> {
    crate::audit::check_private_path(path)?;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(denied(path, e)),
    };
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(denied(path, "unexpected file type"));
    }
    let name = to_wide_nul(&path.to_string_lossy())?;
    if !Descriptor::read(&name)
        .and_then(|sd| sd.private_access(directory))
        .map_err(|e| denied(path, e))?
    {
        return Err(denied(
            path,
            "expected a protected DACL allowing writes only to SYSTEM and Administrators",
        ));
    }
    if !directory {
        let file = File::open(path).map_err(|e| denied(path, e))?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: The file remains open for this call and info is writable.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|e| denied(path, e))?;
        if info.nNumberOfLinks != 1 {
            return Err(denied(path, "unexpected hard link"));
        }
    }
    Ok(())
}

pub(super) fn secure_directory(path: &Path) -> Result<(), HelperError> {
    crate::audit::check_private_path(path)?;
    let name = to_wide_nul(&path.to_string_lossy())?;
    let sd = Descriptor::from_sddl(DIRECTORY_ACL).map_err(|e| denied(path, e))?;
    // SAFETY: Both the descriptor and name remain valid until creation returns.
    if let Err(e) = unsafe { CreateDirectoryW(PCWSTR(name.as_ptr()), Some(&sd.attributes())) }
        && e.code() != ERROR_ALREADY_EXISTS.to_hresult()
    {
        return Err(denied(path, e));
    }
    verify(path, true, true)
}

pub(super) fn new_executable(path: &Path) -> Result<File, HelperError> {
    let name = to_wide_nul(&path.to_string_lossy())?;
    let sd = Descriptor::from_sddl(FILE_ACL).map_err(|e| denied(path, e))?;
    // SAFETY: CREATE_NEW fails on any existing name. The returned handle passes to File once.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            Some(&sd.attributes()),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| denied(path, e))?;
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_is_created_exclusively_and_existing_files_are_untouched() {
        use std::io::Write;
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("helper.exe");
        let mut file = new_executable(&path).unwrap();
        file.write_all(b"original").unwrap();
        drop(file);
        assert!(new_executable(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), b"original");
    }

    #[test]
    fn only_protected_system_and_administrators_can_control_the_task_binary() {
        assert!(
            Descriptor::from_sddl(DIRECTORY_ACL)
                .unwrap()
                .private_access(true)
                .unwrap()
        );
        assert!(
            Descriptor::from_sddl(FILE_ACL)
                .unwrap()
                .private_access(false)
                .unwrap()
        );
        assert!(
            Descriptor::from_sddl(w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFX;;;BU)"))
                .unwrap()
                .private_access(false)
                .unwrap()
        );
        assert!(
            !Descriptor::from_sddl(w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FW;;;BU)"))
                .unwrap()
                .private_access(false)
                .unwrap()
        );
        for sddl in [
            w!("O:WDG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
            w!("O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FW;;;BU)"),
            w!("O:BAG:BAD:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
            FILE_ACL,
        ] {
            assert!(
                !Descriptor::from_sddl(sddl)
                    .unwrap()
                    .private_access(true)
                    .unwrap()
            );
        }
    }
}
