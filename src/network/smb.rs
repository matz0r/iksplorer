//! Access SMB directories and files through Samba's libsmbclient.so.0.

use crate::transfers::Progress;
use libloading::Library;
use std::{
    ffi::{CStr, CString, OsString, c_char, c_int, c_void},
    fs::{OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{OpenOptionsExt, PermissionsExt},
    },
    path::PathBuf,
    ptr::{self, NonNull},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::SystemTime,
};

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub name: Vec<u8>,
    pub directory: bool,
    pub reparse: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
}

type ContextPtr = *mut c_void;
type DirectoryPtr = *mut c_void;
type AuthFn = extern "C" fn(
    ContextPtr,
    *const c_char,
    *const c_char,
    *mut c_char,
    c_int,
    *mut c_char,
    c_int,
    *mut c_char,
    c_int,
);
type OpenDir = unsafe extern "C" fn(ContextPtr, *const c_char) -> DirectoryPtr;
type ReadDir = unsafe extern "C" fn(ContextPtr, DirectoryPtr) -> *const FileInfo;
type CloseHandle = unsafe extern "C" fn(ContextPtr, DirectoryPtr) -> c_int;
type OpenFile =
    unsafe extern "C" fn(ContextPtr, *const c_char, c_int, libc::mode_t) -> DirectoryPtr;
type ReadFile = unsafe extern "C" fn(ContextPtr, DirectoryPtr, *mut c_void, usize) -> isize;

type WriteFile = unsafe extern "C" fn(ContextPtr, DirectoryPtr, *const c_void, usize) -> isize;
type PathOp = unsafe extern "C" fn(ContextPtr, *const c_char) -> c_int;
type Mkdir = unsafe extern "C" fn(ContextPtr, *const c_char, libc::mode_t) -> c_int;
type Rename = unsafe extern "C" fn(ContextPtr, *const c_char, ContextPtr, *const c_char) -> c_int;

// The public libsmb_file_info layout from libsmbclient.h.
#[repr(C)]
struct FileInfo {
    size: u64,
    attributes: u16,
    uid: libc::uid_t,
    gid: libc::gid_t,
    birth: libc::timespec,
    modified: libc::timespec,
    accessed: libc::timespec,
    changed: libc::timespec,
    name: *const c_char,
    short_name: *const c_char,
}

// Keep the library loaded as long as any of its function pointers can be used.
struct Api {
    _library: Library,
    new: unsafe extern "C" fn() -> ContextPtr,
    init: unsafe extern "C" fn(ContextPtr) -> ContextPtr,
    free: unsafe extern "C" fn(ContextPtr, c_int) -> c_int,
    timeout: unsafe extern "C" fn(ContextPtr, c_int),
    auth_callback: unsafe extern "C" fn(ContextPtr, AuthFn),
    set_userdata: unsafe extern "C" fn(ContextPtr, *mut c_void),
    get_userdata: unsafe extern "C" fn(ContextPtr) -> *mut c_void,
    use_kerberos: unsafe extern "C" fn(ContextPtr, c_int),
    no_anonymous_fallback: unsafe extern "C" fn(ContextPtr, c_int),
    open_dir: unsafe extern "C" fn(ContextPtr) -> OpenDir,
    read_dir: unsafe extern "C" fn(ContextPtr) -> ReadDir,
    close_dir: unsafe extern "C" fn(ContextPtr) -> CloseHandle,
    open_file: unsafe extern "C" fn(ContextPtr) -> OpenFile,
    read_file: unsafe extern "C" fn(ContextPtr) -> ReadFile,
    close_file: unsafe extern "C" fn(ContextPtr) -> CloseHandle,
    write_file: unsafe extern "C" fn(ContextPtr) -> WriteFile,
    unlink: unsafe extern "C" fn(ContextPtr) -> PathOp,
    rmdir: unsafe extern "C" fn(ContextPtr) -> PathOp,
    mkdir: unsafe extern "C" fn(ContextPtr) -> Mkdir,
    rename: unsafe extern "C" fn(ContextPtr) -> Rename,
}

impl Api {
    fn load() -> Result<Self, String> {
        // These symbols and their signatures are from Samba's public libsmbclient.h.
        unsafe {
            let library = Library::new("libsmbclient.so.0").map_err(|error| {
                format!("Install the Samba client library (libsmbclient) to browse shares directly: {error}")
            })?;
            let result: Result<Self, libloading::Error> = (|| {
                Ok(Self {
                    new: *library.get(b"smbc_new_context\0")?,
                    init: *library.get(b"smbc_init_context\0")?,
                    free: *library.get(b"smbc_free_context\0")?,
                    timeout: *library.get(b"smbc_setTimeout\0")?,
                    auth_callback: *library.get(b"smbc_setFunctionAuthDataWithContext\0")?,
                    set_userdata: *library.get(b"smbc_setOptionUserData\0")?,
                    get_userdata: *library.get(b"smbc_getOptionUserData\0")?,
                    use_kerberos: *library.get(b"smbc_setOptionUseKerberos\0")?,
                    no_anonymous_fallback: *library.get(b"smbc_setOptionNoAutoAnonymousLogin\0")?,
                    open_dir: *library.get(b"smbc_getFunctionOpendir\0")?,
                    read_dir: *library.get(b"smbc_getFunctionReaddirPlus\0")?,
                    close_dir: *library.get(b"smbc_getFunctionClosedir\0")?,
                    open_file: *library.get(b"smbc_getFunctionOpen\0")?,
                    read_file: *library.get(b"smbc_getFunctionRead\0")?,
                    close_file: *library.get(b"smbc_getFunctionClose\0")?,
                    write_file: *library.get(b"smbc_getFunctionWrite\0")?,
                    unlink: *library.get(b"smbc_getFunctionUnlink\0")?,
                    rmdir: *library.get(b"smbc_getFunctionRmdir\0")?,
                    mkdir: *library.get(b"smbc_getFunctionMkdir\0")?,
                    rename: *library.get(b"smbc_getFunctionRename\0")?,
                    _library: library,
                })
            })();
            let api = result.map_err(|error| {
                format!("Cannot use the installed Samba client library: {error}")
            })?;
            // Older libraries need this before contexts are used from several
            // threads. Later versions keep the symbol for compatibility.
            if let Ok(thread_posix) = api
                ._library
                .get::<unsafe extern "C" fn()>(b"smbc_thread_posix\0")
            {
                thread_posix();
            }
            Ok(api)
        }
    }
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
// libsmbclient uses process-global Samba state while creating, initializing and
// freeing a context. Operations on an initialized context only use that context,
// so they run without this lock and workers do not wait for each other.
static SMB_LOCK: Mutex<()> = Mutex::new(());

fn smb_lock() -> MutexGuard<'static, ()> {
    // The lock guards no data, so a panic in another worker leaves nothing broken.
    SMB_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Session<'a> {
    api: &'a Api,
    ptr: NonNull<c_void>,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // The context belongs to this worker. Force any cached connections to close.
        let _guard = smb_lock();
        unsafe { (self.api.free)(self.ptr.as_ptr(), 1) };
    }
}

struct Login<'a> {
    domain: Option<&'a str>,
    username: &'a str,
    password: &'a str,
}

extern "C" fn authenticate(
    context: ContextPtr,
    _server: *const c_char,
    _share: *const c_char,
    domain: *mut c_char,
    domain_len: c_int,
    username: *mut c_char,
    username_len: c_int,
    password: *mut c_char,
    password_len: c_int,
) {
    let Some(Ok(api)) = API.get() else {
        return;
    };
    // libsmbclient invokes this synchronously with buffers of the indicated
    // sizes and the login passed to the live context as user data.
    unsafe {
        let login = (api.get_userdata)(context).cast::<Login<'_>>();
        if let Some(login) = login.as_ref() {
            if let Some(workgroup) = login.domain {
                copy_auth(workgroup, domain, domain_len);
            }
            copy_auth(login.username, username, username_len);
            copy_auth(login.password, password, password_len);
        }
    }
}

unsafe fn copy_auth(text: &str, dest: *mut c_char, len: c_int) {
    if len <= 0 || dest.is_null() {
        return;
    }
    // Avoid trying a truncated credential if the library cannot fit it.
    if text.len() < len as usize {
        unsafe {
            ptr::copy_nonoverlapping(text.as_ptr(), dest.cast(), text.len());
            dest.add(text.len()).write(0);
        }
    } else {
        unsafe { dest.write(0) };
    }
}

pub(super) fn with_session<T>(
    username: &str,
    password: &str,
    action: impl FnOnce(&Session<'_>) -> Result<T, String>,
) -> Result<T, String> {
    let api = API.get_or_init(Api::load).as_ref().map_err(Clone::clone)?;
    let (domain, username) = username
        .split_once(['\\', '/'])
        .map_or((None, username), |(domain, username)| {
            (Some(domain), username)
        });
    let login = Login {
        domain,
        username,
        password,
    };

    // Set up the context under the lock. The Session is built only after the
    // lock is released, because Session::drop takes the same lock to free it.
    let ptr = {
        let _guard = smb_lock();
        unsafe {
            let ptr = NonNull::new((api.new)()).ok_or("Cannot create an SMB client context.")?;
            let ctx = ptr.as_ptr();
            (api.set_userdata)(ctx, ptr::from_ref(&login).cast_mut().cast());
            (api.auth_callback)(ctx, authenticate);
            (api.timeout)(ctx, 10_000);
            (api.use_kerberos)(ctx, 0);
            (api.no_anonymous_fallback)(ctx, i32::from(!username.is_empty()));
            if (api.init)(ctx).is_null() {
                let error = io::Error::last_os_error();
                (api.free)(ctx, 1);
                return Err(format!("Cannot initialize the SMB client: {error}"));
            }
            ptr
        }
    };

    // The login is declared first, so it outlives the context that points to
    // it. All handles are used on this thread with the matching context, and
    // directory entries are copied before invoking the library again.
    let session = Session { api, ptr };
    action(&session)
}

pub(super) fn list_directory(
    url: &str,
    username: &str,
    password: &str,
) -> Result<Vec<Entry>, String> {
    with_session(username, password, |session| {
        session
            .list(url)
            .map_err(|error| format!("Cannot list the shared folder: {error}"))
    })
}

impl Session<'_> {
    pub(super) fn list(&self, url: &str) -> io::Result<Vec<Entry>> {
        let url = CString::new(url)?;
        let ctx = self.ptr.as_ptr();
        // These are context-local handles, kept on this worker until closed.
        unsafe {
            let directory = (self.api.open_dir)(ctx)(ctx, url.as_ptr());
            if directory.is_null() {
                return Err(io::Error::last_os_error());
            }
            let result = read_entries(ctx, directory, (self.api.read_dir)(ctx));
            (self.api.close_dir)(ctx)(ctx, directory);
            result
        }
    }

    fn open(&self, url: &str, flags: c_int) -> io::Result<RemoteHandle<'_>> {
        let url = CString::new(url)?;
        let ctx = self.ptr.as_ptr();
        let pointer = unsafe { (self.api.open_file)(ctx)(ctx, url.as_ptr(), flags, 0o666) };
        let pointer = NonNull::new(pointer).ok_or_else(io::Error::last_os_error)?;
        Ok(RemoteHandle {
            session: self,
            pointer: Some(pointer),
        })
    }

    pub(super) fn open_read(&self, url: &str) -> io::Result<RemoteHandle<'_>> {
        self.open(url, libc::O_RDONLY)
    }

    pub(super) fn read_to(&self, url: &str, output: &mut impl Write) -> io::Result<()> {
        let mut file = self.open_read(url)?;
        io::copy(&mut file, output)?;
        file.close()
    }

    pub(super) fn create_file(
        &self,
        url: &str,
        input: &mut impl Read,
        progress: &mut Progress,
    ) -> io::Result<()> {
        progress.check_cancelled()?;
        let mut file = self.open(url, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        let result = progress.copy(input, &mut file).and(file.close());
        if result.is_err() {
            let _ = self.remove_file(url);
        }
        // Once the file was created, a later error must not trigger a retry
        // under a numbered name as though creation had collided.
        result
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::other(error)
                } else {
                    error
                }
            })
            .map(|_| ())
    }

    pub(super) fn create_directory(&self, url: &str) -> io::Result<()> {
        let url = CString::new(url)?;
        let ctx = self.ptr.as_ptr();
        smb_status(unsafe { (self.api.mkdir)(ctx)(ctx, url.as_ptr(), 0o777) })
    }

    pub(super) fn rename(&self, source: &str, target: &str) -> io::Result<()> {
        let source = CString::new(source)?;
        let target = CString::new(target)?;
        let ctx = self.ptr.as_ptr();
        smb_status(unsafe { (self.api.rename)(ctx)(ctx, source.as_ptr(), ctx, target.as_ptr()) })
    }

    pub(super) fn remove_directory(&self, url: &str) -> io::Result<()> {
        let url = CString::new(url)?;
        let ctx = self.ptr.as_ptr();
        smb_status(unsafe { (self.api.rmdir)(ctx)(ctx, url.as_ptr()) })
    }

    pub(super) fn remove_file(&self, url: &str) -> io::Result<()> {
        let url = CString::new(url)?;
        let ctx = self.ptr.as_ptr();
        smb_status(unsafe { (self.api.unlink)(ctx)(ctx, url.as_ptr()) })
    }
}

fn smb_status(result: c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) struct RemoteHandle<'a> {
    session: &'a Session<'a>,
    pointer: Option<NonNull<c_void>>,
}

impl RemoteHandle<'_> {
    fn close(mut self) -> io::Result<()> {
        self.close_handle()
    }

    fn close_handle(&mut self) -> io::Result<()> {
        if let Some(pointer) = self.pointer.take() {
            let ctx = self.session.ptr.as_ptr();
            smb_status(unsafe { (self.session.api.close_file)(ctx)(ctx, pointer.as_ptr()) })
        } else {
            Ok(())
        }
    }
}

impl Drop for RemoteHandle<'_> {
    fn drop(&mut self) {
        let _ = self.close_handle();
    }
}

impl Read for RemoteHandle<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let ctx = self.session.ptr.as_ptr();
        let count = unsafe {
            (self.session.api.read_file)(ctx)(
                ctx,
                self.pointer.unwrap().as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        usize::try_from(count).map_err(|_| io::Error::last_os_error())
    }
}

impl Write for RemoteHandle<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let ctx = self.session.ptr.as_ptr();
        let count = unsafe {
            (self.session.api.write_file)(ctx)(
                ctx,
                self.pointer.unwrap().as_ptr(),
                buffer.as_ptr().cast(),
                buffer.len(),
            )
        };
        usize::try_from(count).map_err(|_| io::Error::last_os_error())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

unsafe fn read_entries(
    ctx: ContextPtr,
    directory: DirectoryPtr,
    next: ReadDir,
) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    loop {
        // readdir returns NULL for both EOF and failure. Clear errno first.
        let raw = unsafe {
            *libc::__errno_location() = 0;
            next(ctx, directory)
        };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(0) {
                return Err(error);
            }
            break;
        }
        // Samba owns the entry and its NUL-terminated name until the next call.
        let info = unsafe { &*raw };
        if info.name.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid SMB directory entry.",
            ));
        }
        let name = unsafe { CStr::from_ptr(info.name) }.to_bytes();
        if !valid_name(name) {
            continue;
        }
        const DOS_DIRECTORY: u16 = 0x10;
        const DOS_REPARSE_POINT: u16 = 0x400;
        let directory = info.attributes & DOS_DIRECTORY != 0;
        let seconds = i64::try_from(i128::from(info.modified.tv_sec)).ok();
        let nanos = u32::try_from(info.modified.tv_nsec).ok();
        let modified = seconds
            .zip(nanos)
            .and_then(|(secs, nanos)| chrono::DateTime::from_timestamp(secs, nanos))
            .map(SystemTime::from);
        entries.push(Entry {
            name: name.to_vec(),
            directory,
            reparse: info.attributes & DOS_REPARSE_POINT != 0,
            size: (!directory).then_some(info.size),
            modified,
        });
    }
    entries.sort_unstable_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(entries)
}

pub(super) fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && !matches!(name, b"." | b"..")
        && !name.iter().any(|b| matches!(b, b'/' | b'\\' | 0))
}

pub(super) fn temporary_copy(
    url: &str,
    name: Vec<u8>,
    size: Option<u64>,
    username: &str,
    password: &str,
    progress: &mut Progress,
) -> Result<PathBuf, String> {
    if !valid_name(&name) {
        return Err("The SMB filename is invalid.".into());
    }
    progress.begin("Downloading", size);
    progress.current(std::ffi::OsStr::from_bytes(&name));
    let directory = super::opened::create_folder(size)?;
    let path = directory.join(OsString::from_vec(name));
    let result = (|| {
        let local_error = |error| format!("Cannot save the temporary SMB copy: {error}");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(local_error)?;
        with_session(username, password, |session| {
            session
                .read_to(url, &mut progress.writer(&mut file))
                .map_err(|error| format!("Cannot download the SMB file: {error}"))
        })?;
        file.set_permissions(Permissions::from_mode(0o400))
            .map_err(local_error)?;
        progress.item_done();
        Ok(path)
    })();

    if result.is_err() {
        super::opened::discard(&directory);
    }
    result
}

/// A server-provided name is one path component, including any literal percent.
pub(super) fn append_component(url: &mut String, component: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    url.push('/');
    for &byte in component {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            url.push(char::from(byte));
        } else {
            url.push('%');
            url.push(char::from(HEX[usize::from(byte >> 4)]));
            url.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smb_components_encode_literal_delimiters_and_non_ascii_bytes() {
        let mut url = "smb://server".to_owned();
        append_component(&mut url, b"Team #1");
        append_component(&mut url, "café%20?".as_bytes());
        assert_eq!(url, "smb://server/Team%20%231/caf%C3%A9%2520%3F");
    }
}
