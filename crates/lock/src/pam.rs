//! Password check through Linux-PAM, loaded with `dlopen` (`libpam.so.0`) so
//! the build needs no PAM headers and no link-time libpam.
//!
//! The C ABI below is declared by hand from Linux-PAM's
//! `security/_pam_types.h` and `security/pam_appl.h`.

use crate::{AuthResult, Authenticator, LOG_TAG};
use libloading::Library;
use opusdm_ipc::err_log;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr;

/// The PAM service of the locker (`/etc/pam.d/opusdm-lock`).
pub const PAM_SERVICE: &str = "opusdm-lock";
/// The service used when `/etc/pam.d/opusdm-lock` is missing.
pub const FALLBACK_SERVICE: &str = "login";
/// Where the PAM service files live.
pub const PAM_CONFIG_DIR: &str = "/etc/pam.d";
/// The Linux-PAM shared library.
const LIBPAM: &str = "libpam.so.0";

// Linux-PAM return codes, message styles and flags (security/_pam_types.h).
const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_AUTH_ERR: c_int = 7;
const PAM_NEW_AUTHTOK_REQD: c_int = 12;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
const PAM_MAX_NUM_MSG: c_int = 32;
const PAM_DISALLOW_NULL_AUTHTOK: c_int = 0x0001;

/// `struct pam_message`.
#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

/// `struct pam_response`. PAM frees `resp` and the array with `free(3)`.
#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

/// The conversation function. Linux-PAM passes `msg` as an array of
/// `num_msg` pointers to messages.
type ConvFn = unsafe extern "C" fn(c_int, *const *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int;

/// `struct pam_conv`.
#[repr(C)]
struct PamConv {
    conv: Option<ConvFn>,
    appdata_ptr: *mut c_void,
}

/// Opaque `pam_handle_t`.
#[repr(C)]
struct PamHandle {
    _private: [u8; 0],
}

type StartFn = unsafe extern "C" fn(*const c_char, *const c_char, *const PamConv, *mut *mut PamHandle) -> c_int;
#[cfg(test)]
type StartConfdirFn =
    unsafe extern "C" fn(*const c_char, *const c_char, *const PamConv, *const c_char, *mut *mut PamHandle) -> c_int;
type FlagsFn = unsafe extern "C" fn(*mut PamHandle, c_int) -> c_int;
type EndFn = unsafe extern "C" fn(*mut PamHandle, c_int) -> c_int;
type StrerrorFn = unsafe extern "C" fn(*mut PamHandle, c_int) -> *const c_char;

/// What the conversation callback answers with.
struct ConvData {
    /// NUL-terminated password, owned by [`Pam::check`] for the whole PAM
    /// transaction.
    password: *const c_char,
}

/// The PAM service to use given the service directory `dir`: `opusdm-lock`
/// when `dir/opusdm-lock` exists, else `login` (logged).
pub fn service_in(dir: &Path) -> String {
    let file = dir.join(PAM_SERVICE);
    if file.is_file() { return PAM_SERVICE.to_string(); }
    err_log!(LOG_TAG, "{} is missing, using the PAM service {FALLBACK_SERVICE}", file.display());
    FALLBACK_SERVICE.to_string()
}

/// The PAM service to use on this system ([`service_in`] of `/etc/pam.d`).
pub fn default_service() -> String {
    service_in(Path::new(PAM_CONFIG_DIR))
}

/// Linux-PAM loaded with `dlopen`, for one service. Owns the library handle;
/// every PAM transaction starts and ends inside one [`Authenticator::check`],
/// so no PAM handle outlives a call. Dropping it closes the library.
pub struct Pam {
    service: CString,
    start: StartFn,
    authenticate: FlagsFn,
    acct_mgmt: FlagsFn,
    end: EndFn,
    strerror: StrerrorFn,
    /// Test only: `pam_start_confdir` and the private service directory.
    #[cfg(test)]
    confdir: Option<(StartConfdirFn, CString)>,
    /// Declared last: the function pointers above point into it.
    _lib: Library,
}

impl Pam {
    /// Load `libpam.so.0` and resolve the functions, for `service`.
    pub fn open(service: &str) -> Result<Pam, String> {
        let service = CString::new(service).map_err(|_| format!("PAM service name {service:?} has a NUL byte"))?;
        // SAFETY: loading libpam runs its ELF constructors; Linux-PAM has no
        // constructor with side effects beyond its own initialisation.
        let lib = unsafe { Library::new(LIBPAM) }.map_err(|e| format!("cannot load {LIBPAM}: {e}"))?;
        // SAFETY: each type matches the Linux-PAM prototype of that symbol
        // (security/pam_appl.h); the pointers are used only while `lib`,
        // stored in the same struct, is loaded.
        unsafe {
            Ok(Pam {
                service,
                start: _symbol::<StartFn>(&lib, b"pam_start\0")?,
                authenticate: _symbol::<FlagsFn>(&lib, b"pam_authenticate\0")?,
                acct_mgmt: _symbol::<FlagsFn>(&lib, b"pam_acct_mgmt\0")?,
                end: _symbol::<EndFn>(&lib, b"pam_end\0")?,
                strerror: _symbol::<StrerrorFn>(&lib, b"pam_strerror\0")?,
                #[cfg(test)]
                confdir: None,
                _lib: lib,
            })
        }
    }

    /// Test only: like [`Pam::open`], but the service file is read from
    /// `confdir` through `pam_start_confdir` (Linux-PAM >= 1.4), never /etc.
    #[cfg(test)]
    fn open_in(service: &str, confdir: &Path) -> Result<Pam, String> {
        use std::os::unix::ffi::OsStrExt;
        let mut pam = Pam::open(service)?;
        let dir = CString::new(confdir.as_os_str().as_bytes()).map_err(|_| "confdir has a NUL byte".to_string())?;
        // SAFETY: the type matches the Linux-PAM prototype of pam_start_confdir.
        let f = unsafe { _symbol::<StartConfdirFn>(&pam._lib, b"pam_start_confdir\0")? };
        pam.confdir = Some((f, dir));
        Ok(pam)
    }

    /// `pam_start` (or, in tests, `pam_start_confdir`) for `user` with `conv`.
    ///
    /// # Safety
    /// `conv` and what its `appdata_ptr` points to must stay valid until the
    /// handle written to `pamh` is passed to `pam_end`.
    unsafe fn _start(&self, user: &CStr, conv: &PamConv, pamh: &mut *mut PamHandle) -> c_int {
        #[cfg(test)]
        if let Some((start_confdir, dir)) = &self.confdir {
            return start_confdir(self.service.as_ptr(), user.as_ptr(), conv, dir.as_ptr(), pamh);
        }
        (self.start)(self.service.as_ptr(), user.as_ptr(), conv, pamh)
    }

    /// Text of PAM error `code`.
    fn _error_text(&self, pamh: *mut PamHandle, code: c_int) -> String {
        // SAFETY: pam_strerror only reads `code` and returns a pointer to a
        // static (or handle-owned) string; `pamh` is a live handle or NULL.
        let text = unsafe { (self.strerror)(pamh, code) };
        if text.is_null() { return format!("PAM error {code}"); }
        // SAFETY: not NULL, and Linux-PAM returns a NUL-terminated string.
        let text = unsafe { CStr::from_ptr(text) };
        format!("{} ({code})", text.to_string_lossy())
    }

    /// One PAM transaction for `user` answering with the NUL-terminated
    /// `secret`. `pam_end` always runs once a handle exists.
    fn _run(&self, user: &CStr, secret: &[u8]) -> AuthResult {
        let data = ConvData { password: secret.as_ptr().cast() };
        let conv = PamConv { conv: Some(_conversation), appdata_ptr: ptr::addr_of!(data).cast_mut().cast() };
        let mut pamh: *mut PamHandle = ptr::null_mut();
        // SAFETY: `conv` and `data` are locals declared before `guard`, so
        // they are dropped after it, i.e. after pam_end.
        let rc = unsafe { self._start(user, &conv, &mut pamh) };
        if rc != PAM_SUCCESS || pamh.is_null() {
            if !pamh.is_null() {
                // SAFETY: a handle returned by pam_start, ended once here.
                unsafe { (self.end)(pamh, rc) };
            }
            let text = self._error_text(ptr::null_mut(), rc);
            err_log!(LOG_TAG, "pam_start failed: {text}");
            return AuthResult::Error(format!("PAM start failed: {text}"));
        }
        let mut guard = EndGuard { end: self.end, pamh, status: rc };

        // SAFETY: `pamh` is the live handle owned by `guard`.
        let rc = unsafe { (self.authenticate)(pamh, PAM_DISALLOW_NULL_AUTHTOK) };
        guard.status = rc;
        if rc == PAM_AUTH_ERR {
            err_log!(LOG_TAG, "authentication failed: {}", self._error_text(pamh, rc));
            return AuthResult::Wrong;
        }
        if rc != PAM_SUCCESS {
            let text = self._error_text(pamh, rc);
            err_log!(LOG_TAG, "pam_authenticate failed: {text}");
            return AuthResult::Error(text);
        }

        // SAFETY: as above.
        let rc = unsafe { (self.acct_mgmt)(pamh, 0) };
        guard.status = rc;
        if rc == PAM_NEW_AUTHTOK_REQD {
            err_log!(LOG_TAG, "password expired, unlocking anyway (the password was right)");
            guard.status = PAM_SUCCESS;
            return AuthResult::Ok;
        }
        if rc != PAM_SUCCESS {
            let text = self._error_text(pamh, rc);
            err_log!(LOG_TAG, "pam_acct_mgmt failed: {text}");
            return AuthResult::Error(text);
        }
        AuthResult::Ok
    }
}

impl Authenticator for Pam {
    /// Check `password` for `user` with one PAM transaction. The locker's own
    /// NUL-terminated copy of the password is overwritten before returning.
    fn check(&mut self, user: &str, password: &str) -> AuthResult {
        let Ok(user) = CString::new(user) else {
            err_log!(LOG_TAG, "user name has a NUL byte");
            return AuthResult::Error("user name has a NUL byte".to_string());
        };
        if password.as_bytes().contains(&0) {
            err_log!(LOG_TAG, "password has a NUL byte, refused");
            return AuthResult::Wrong;
        }
        let mut secret = Vec::with_capacity(password.len() + 1);
        secret.extend_from_slice(password.as_bytes());
        secret.push(0);
        let result = self._run(&user, &secret);
        _wipe(&mut secret);
        result
    }
}

/// Ends a PAM handle on drop, with the last status: `pam_end` runs on every
/// path, early returns included.
struct EndGuard {
    end: EndFn,
    pamh: *mut PamHandle,
    status: c_int,
}

impl Drop for EndGuard {
    /// Call `pam_end` once.
    fn drop(&mut self) {
        // SAFETY: `pamh` came from a successful pam_start and is ended only
        // here, once.
        let rc = unsafe { (self.end)(self.pamh, self.status) };
        if rc != PAM_SUCCESS { err_log!(LOG_TAG, "pam_end failed: {rc}"); }
    }
}

/// Resolve `name` in `lib` as a `T` and copy it out.
///
/// # Safety
/// `T` must be the right function pointer type for `name`, and the result
/// must not be called after `lib` is unloaded.
unsafe fn _symbol<T: Copy>(lib: &Library, name: &[u8]) -> Result<T, String> {
    let sym = lib
        .get::<T>(name)
        .map_err(|e| format!("{LIBPAM}: missing {}: {e}", String::from_utf8_lossy(name).trim_end_matches('\0')))?;
    Ok(*sym)
}

/// Overwrite `bytes` with zeros in a way the compiler does not drop.
fn _wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Free the first `count` replies of `replies` (wiping each answer) and the
/// array itself.
///
/// # Safety
/// `replies` comes from `calloc` with at least `count` entries, each `resp`
/// NULL or from `strdup`.
unsafe fn _free_replies(replies: *mut PamResponse, count: usize) {
    for i in 0..count {
        // SAFETY: `i < count`, inside the calloc array; each `resp` is NULL or
        // a strdup string of `strlen` bytes.
        let r = replies.add(i);
        let p = (*r).resp;
        if p.is_null() { continue; }
        let len = libc::strlen(p);
        _wipe(std::slice::from_raw_parts_mut(p.cast::<u8>(), len));
        libc::free(p.cast());
    }
    libc::free(replies.cast());
}

/// The PAM conversation: an echo-off prompt is answered with the password,
/// copied into `strdup` memory that PAM frees; text and error messages get no
/// answer and are logged. An echo-on prompt (a user name, a second factor,
/// any visible question) is never answered with the password: the prompt is
/// logged and the whole conversation fails with `PAM_CONV_ERR`, so the check
/// fails closed. On any failure nothing is handed to PAM.
///
/// # Safety
/// Called by Linux-PAM: `msg` holds `num_msg` message pointers, `resp` is
/// writable and `appdata` is the [`ConvData`] given to `pam_start`.
unsafe extern "C" fn _conversation(
    num_msg: c_int,
    msg: *const *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata: *mut c_void,
) -> c_int {
    if num_msg <= 0 || num_msg > PAM_MAX_NUM_MSG {
        err_log!(LOG_TAG, "PAM conversation: bad message count {num_msg}");
        return PAM_CONV_ERR;
    }
    if msg.is_null() || resp.is_null() || appdata.is_null() {
        err_log!(LOG_TAG, "PAM conversation: NULL argument");
        return PAM_CONV_ERR;
    }
    // SAFETY: `appdata` is the `ConvData` that `_run` passed to pam_start,
    // alive until pam_end (checked not NULL above).
    let data = &*(appdata as *const ConvData);
    let count = num_msg as usize;
    // SAFETY: calloc of `count` (1..=32) zeroed responses; PAM frees it.
    let replies = libc::calloc(count, std::mem::size_of::<PamResponse>()).cast::<PamResponse>();
    if replies.is_null() {
        err_log!(LOG_TAG, "PAM conversation: out of memory");
        return PAM_BUF_ERR;
    }
    for i in 0..count {
        // SAFETY: Linux-PAM passes `num_msg` message pointers in `msg`.
        let m = *msg.add(i);
        if m.is_null() {
            err_log!(LOG_TAG, "PAM conversation: NULL message {i}");
            _free_replies(replies, count);
            return PAM_CONV_ERR;
        }
        // SAFETY: `m` is not NULL and `msg` is NULL or a C string.
        let text = if (*m).msg.is_null() { String::new() } else { CStr::from_ptr((*m).msg).to_string_lossy().into_owned() };
        match (*m).msg_style {
            PAM_PROMPT_ECHO_ON => {
                err_log!(LOG_TAG, "PAM conversation: echo-on prompt {text:?} not answered with the password, check refused");
                _free_replies(replies, count);
                return PAM_CONV_ERR;
            }
            PAM_PROMPT_ECHO_OFF => {
                // SAFETY: `password` is NUL-terminated and alive; strdup memory
                // is what PAM expects to free (and wipes, in pam_unix).
                let answer = libc::strdup(data.password);
                if answer.is_null() {
                    err_log!(LOG_TAG, "PAM conversation: out of memory");
                    _free_replies(replies, count);
                    return PAM_BUF_ERR;
                }
                (*replies.add(i)).resp = answer;
            }
            PAM_ERROR_MSG => err_log!(LOG_TAG, "PAM: {text}"),
            PAM_TEXT_INFO => opusdm_ipc::debug_log!(LOG_TAG, "PAM: {text}"),
            style => {
                err_log!(LOG_TAG, "PAM conversation: unknown message style {style}");
                _free_replies(replies, count);
                return PAM_CONV_ERR;
            }
        }
    }
    // SAFETY: `resp` is writable (checked not NULL); PAM owns `replies` now.
    *resp = replies;
    PAM_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake password used only by these tests.
    const FAKE_PASSWORD: &str = "fake-test-pw";

    /// Run [`_conversation`] on `msgs` with `password`; the replies as
    /// strings (None = no answer), or the error code.
    fn converse(msgs: &[(c_int, &str)], password: &str) -> Result<Vec<Option<String>>, c_int> {
        let texts: Vec<CString> = msgs.iter().map(|(_, t)| CString::new(*t).unwrap()).collect();
        let messages: Vec<PamMessage> =
            msgs.iter().zip(&texts).map(|((style, _), t)| PamMessage { msg_style: *style, msg: t.as_ptr() }).collect();
        let pointers: Vec<*const PamMessage> = messages.iter().map(|m| m as *const PamMessage).collect();
        let secret = CString::new(password).unwrap();
        let data = ConvData { password: secret.as_ptr() };
        let mut resp: *mut PamResponse = ptr::null_mut();
        let n = c_int::try_from(msgs.len()).unwrap();
        // SAFETY: the pointers, the messages and `data` live to the end of the function.
        let rc = unsafe { _conversation(n, pointers.as_ptr(), &mut resp, ptr::addr_of!(data).cast_mut().cast()) };
        if rc != PAM_SUCCESS {
            assert!(resp.is_null(), "no replies on failure");
            return Err(rc);
        }
        let mut out = Vec::new();
        // SAFETY: on success `resp` holds `msgs.len()` replies from calloc / strdup.
        unsafe {
            for i in 0..msgs.len() {
                let p = (*resp.add(i)).resp;
                assert_eq!((*resp.add(i)).resp_retcode, 0);
                out.push(if p.is_null() { None } else { Some(CStr::from_ptr(p).to_string_lossy().into_owned()) });
            }
            _free_replies(resp, msgs.len());
        }
        Ok(out)
    }

    #[test]
    fn pam_conversation_answers_echo_off_with_the_password() {
        let got = converse(&[(PAM_TEXT_INFO, "hello"), (PAM_PROMPT_ECHO_OFF, "Password: ")], FAKE_PASSWORD).unwrap();
        assert_eq!(got, vec![None, Some(FAKE_PASSWORD.to_string())]);
        let got = converse(&[(PAM_ERROR_MSG, "oops"), (PAM_PROMPT_ECHO_OFF, "Password: ")], FAKE_PASSWORD).unwrap();
        assert_eq!(got, vec![None, Some(FAKE_PASSWORD.to_string())]);
    }

    #[test]
    fn pam_conversation_never_answers_echo_on_with_the_password() {
        assert_eq!(converse(&[(PAM_PROMPT_ECHO_ON, "login: ")], FAKE_PASSWORD), Err(PAM_CONV_ERR));
        // An echo-off answer already built for an earlier message is freed too.
        assert_eq!(
            converse(&[(PAM_PROMPT_ECHO_OFF, "Password: "), (PAM_PROMPT_ECHO_ON, "Code: ")], FAKE_PASSWORD),
            Err(PAM_CONV_ERR)
        );
    }

    #[test]
    fn pam_conversation_refuses_bad_input() {
        assert_eq!(converse(&[], FAKE_PASSWORD), Err(PAM_CONV_ERR));
        assert_eq!(converse(&[(PAM_PROMPT_ECHO_OFF, "Password: "), (99, "?")], FAKE_PASSWORD), Err(PAM_CONV_ERR));
        let too_many: Vec<(c_int, &str)> = (0..33).map(|_| (PAM_TEXT_INFO, "x")).collect();
        assert_eq!(converse(&too_many, FAKE_PASSWORD), Err(PAM_CONV_ERR));
    }

    #[test]
    fn a_missing_service_file_falls_back_to_login() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(service_in(dir.path()), "login");
        std::fs::write(dir.path().join(PAM_SERVICE), "auth required pam_deny.so\n").unwrap();
        assert_eq!(service_in(dir.path()), "opusdm-lock");
    }

    #[test]
    fn wipe_zeroes_the_bytes() {
        let mut v = b"secret".to_vec();
        _wipe(&mut v);
        assert_eq!(v, vec![0u8; 6]);
    }

    /// A private PAM service directory: `permit`, `deny` and `exec` (pam_exec
    /// with expose_authtok: the full conversation, accepting only the fake
    /// password). Never /etc, never a real password.
    fn private_services() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::write(p.join("permit"), "auth required pam_permit.so\naccount required pam_permit.so\n").unwrap();
        std::fs::write(p.join("deny"), "auth required pam_deny.so\naccount required pam_permit.so\n").unwrap();
        let script = p.join("check.sh");
        std::fs::write(&script, format!("#!/bin/sh\npw=$(tr -d '\\000')\n[ \"$pw\" = \"{FAKE_PASSWORD}\" ]\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            p.join("exec"),
            format!("auth required pam_exec.so quiet expose_authtok {}\naccount required pam_permit.so\n", script.display()),
        )
        .unwrap();
        dir
    }

    #[test]
    fn a_private_pam_service_runs_a_real_conversation() {
        let dir = private_services();
        let user = "opusdm-test-user";
        assert_eq!(Pam::open_in("permit", dir.path()).unwrap().check(user, "anything"), AuthResult::Ok);
        assert_eq!(Pam::open_in("deny", dir.path()).unwrap().check(user, FAKE_PASSWORD), AuthResult::Wrong);
        let mut exec = Pam::open_in("exec", dir.path()).unwrap();
        assert_eq!(exec.check(user, FAKE_PASSWORD), AuthResult::Ok);
        assert_ne!(exec.check(user, "not-the-fake-pw"), AuthResult::Ok);
        assert_ne!(exec.check(user, ""), AuthResult::Ok);
        assert_eq!(exec.check(user, FAKE_PASSWORD), AuthResult::Ok, "the same Pam works again");
    }
}
