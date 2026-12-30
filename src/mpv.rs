//! A small, safe-ish wrapper around libmpv's C API.
//!
//! libmpv is loaded when the program starts instead of being linked at build
//! time. That means the player compiles on any OS without mpv's development
//! files, and can show a helpful message when libmpv is missing.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;

use libloading::Library;

const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;

const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_COMMAND_REPLY: c_int = 5;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_PROPERTY_CHANGE: c_int = 22;

const END_FILE_REASON_ERROR: c_int = 4;

const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const RENDER_PARAM_OPENGL_FBO: c_int = 3;
const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
const RENDER_UPDATE_FRAME: u64 = 1;

#[repr(C)]
struct RawEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct RawProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct RawEndFile {
    reason: c_int,
    error: c_int,
    // More fields follow in C; they are not needed here.
}

#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct OpenGlInitParams {
    get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ctx: *mut c_void,
}

#[repr(C)]
struct OpenGlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

type Handle = *mut c_void;
type RenderHandle = *mut c_void;
type Callback = Option<unsafe extern "C" fn(*mut c_void)>;

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            /// Keeps the function pointers above valid.
            _lib: Library,
        }

        impl Api {
            fn from_library(lib: Library) -> Result<Self, String> {
                // SAFETY: the signatures match mpv/client.h and mpv/render.h.
                unsafe {
                    $(let $name = *lib
                        .get(concat!(stringify!($name), "\0").as_bytes())
                        .map_err(|e| e.to_string())?;)*
                    Ok(Self { $($name,)* _lib: lib })
                }
            }
        }
    };
}

api! {
    mpv_client_api_version: fn() -> std::ffi::c_ulong;
    mpv_create: fn() -> Handle;
    mpv_initialize: fn(Handle) -> c_int;
    mpv_terminate_destroy: fn(Handle);
    mpv_error_string: fn(c_int) -> *const c_char;
    mpv_set_option_string: fn(Handle, *const c_char, *const c_char) -> c_int;
    mpv_command_async: fn(Handle, u64, *const *const c_char) -> c_int;
    mpv_observe_property: fn(Handle, u64, *const c_char, c_int) -> c_int;
    mpv_wait_event: fn(Handle, f64) -> *const RawEvent;
    mpv_set_wakeup_callback: fn(Handle, Callback, *mut c_void);
    mpv_render_context_create: fn(*mut RenderHandle, Handle, *mut RenderParam) -> c_int;
    mpv_render_context_set_update_callback: fn(RenderHandle, Callback, *mut c_void);
    mpv_render_context_update: fn(RenderHandle) -> u64;
    mpv_render_context_render: fn(RenderHandle, *mut RenderParam) -> c_int;
    mpv_render_context_free: fn(RenderHandle);
}

impl Api {
    fn load() -> Result<Self, String> {
        let mut last_error = String::new();
        for path in library_candidates() {
            // SAFETY: loading libmpv runs only its normal initialisers.
            match unsafe { Library::new(&path) } {
                Ok(lib) => {
                    let api = Self::from_library(lib)?;
                    let version = unsafe { (api.mpv_client_api_version)() };
                    if version >> 16 != 2 {
                        last_error = format!("{} is too old", path.display());
                        continue;
                    }
                    return Ok(api);
                }
                Err(e) => last_error = e.to_string(),
            }
        }
        Err(last_error)
    }
}

/// Places to look for libmpv: next to the program first, then the system.
fn library_candidates() -> Vec<PathBuf> {
    let names: &[&str] = if cfg!(target_os = "windows") {
        &["libmpv-2.dll", "mpv-2.dll"]
    } else if cfg!(target_os = "macos") {
        &["libmpv.2.dylib", "libmpv.dylib"]
    } else {
        &["libmpv.so.2", "libmpv.so"]
    };
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));

    let mut paths: Vec<PathBuf> = Vec::new();
    paths.extend(exe_dir.iter().flat_map(|d| names.iter().map(|n| d.join(n))));
    paths.extend(names.iter().map(PathBuf::from));
    if cfg!(target_os = "macos") {
        for dir in ["/opt/homebrew/lib", "/usr/local/lib"] {
            paths.extend(names.iter().map(|n| PathBuf::from(dir).join(n)));
        }
    }
    paths
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// The property currently has no value, e.g. the duration with no file open.
    None,
    Flag(bool),
    Double(f64),
    Text(String),
}

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Flag,
    Double,
    Text,
}

#[derive(Debug)]
pub enum Event {
    Property(String, Value),
    FileLoaded,
    /// A file could not be played.
    FileFailed(String),
    CommandFailed(String),
    Shutdown,
}

type Notify = Box<dyn Fn() + Send + Sync>;

unsafe extern "C" fn notify_trampoline(ctx: *mut c_void) {
    // SAFETY: ctx points to the `Notify` that the registering struct owns.
    unsafe { (*(ctx as *const Notify))() }
}

fn cstring(s: &str) -> CString {
    // A NUL cannot occur in a valid path or option, so dropping it is safe.
    CString::new(s.replace('\0', "")).expect("NULs were removed")
}

pub struct Mpv {
    handle: Handle,
    /// Owned by mpv's wakeup callback, freed after the handle is destroyed.
    _wakeup: Box<Notify>,
    api: Api,
}

impl Mpv {
    /// Starts mpv. `notify` is called from another thread when events arrive.
    pub fn new(
        options: &[(String, String)],
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let api = Api::load().map_err(|e| format!("libmpv could not be loaded: {e}"))?;
        // SAFETY: plain C calls on a handle that we own.
        unsafe {
            let handle = (api.mpv_create)();
            if handle.is_null() {
                return Err("mpv could not be created".into());
            }
            let wakeup: Box<Notify> = Box::new(Box::new(notify));
            // From here on, dropping `mpv` cleans up the handle.
            let mpv = Self {
                handle,
                _wakeup: wakeup,
                api,
            };
            for (name, value) in options {
                let (n, v) = (cstring(name), cstring(value));
                let code = (mpv.api.mpv_set_option_string)(handle, n.as_ptr(), v.as_ptr());
                mpv.check(code)
                    .map_err(|e| format!("option {name}={value}: {e}"))?;
            }
            mpv.check((mpv.api.mpv_initialize)(handle))?;
            let ctx = &*mpv._wakeup as *const Notify as *mut c_void;
            (mpv.api.mpv_set_wakeup_callback)(handle, Some(notify_trampoline), ctx);
            Ok(mpv)
        }
    }

    fn check(&self, code: c_int) -> Result<(), String> {
        if code >= 0 {
            return Ok(());
        }
        // SAFETY: mpv returns a static string for every code.
        let text = unsafe { CStr::from_ptr((self.api.mpv_error_string)(code)) };
        Err(text.to_string_lossy().into_owned())
    }

    /// Queues a command. Failures arrive later as [`Event::CommandFailed`].
    pub fn command(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| cstring(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        // SAFETY: mpv copies the arguments before returning.
        unsafe { (self.api.mpv_command_async)(self.handle, 0, ptrs.as_ptr()) };
    }

    pub fn set(&self, property: &str, value: &str) {
        self.command(&["set", property, value]);
    }

    pub fn observe(&self, property: &str, kind: Kind) {
        let format = match kind {
            Kind::Flag => FORMAT_FLAG,
            Kind::Double => FORMAT_DOUBLE,
            Kind::Text => FORMAT_STRING,
        };
        let name = cstring(property);
        // SAFETY: mpv copies the name.
        unsafe { (self.api.mpv_observe_property)(self.handle, 0, name.as_ptr(), format) };
    }

    /// Returns the next waiting event, without blocking.
    pub fn poll_event(&self) -> Option<Event> {
        loop {
            // SAFETY: the event and its data stay valid until the next
            // mpv_wait_event call, and everything is copied out before that.
            unsafe {
                let event = &*(self.api.mpv_wait_event)(self.handle, 0.0);
                match event.event_id {
                    EVENT_NONE => return None,
                    EVENT_SHUTDOWN => return Some(Event::Shutdown),
                    EVENT_FILE_LOADED => return Some(Event::FileLoaded),
                    EVENT_COMMAND_REPLY => {
                        if let Err(e) = self.check(event.error) {
                            return Some(Event::CommandFailed(e));
                        }
                    }
                    EVENT_END_FILE => {
                        let end = &*(event.data as *const RawEndFile);
                        if end.reason == END_FILE_REASON_ERROR {
                            let error = self.check(end.error).err().unwrap_or_default();
                            return Some(Event::FileFailed(error));
                        }
                    }
                    EVENT_PROPERTY_CHANGE => {
                        let prop = &*(event.data as *const RawProperty);
                        let name = CStr::from_ptr(prop.name).to_string_lossy().into_owned();
                        let value = match prop.format {
                            FORMAT_FLAG => Value::Flag(*(prop.data as *const c_int) != 0),
                            FORMAT_DOUBLE => Value::Double(*(prop.data as *const f64)),
                            FORMAT_STRING => {
                                let text = CStr::from_ptr(*(prop.data as *const *const c_char));
                                Value::Text(text.to_string_lossy().into_owned())
                            }
                            _ => Value::None,
                        };
                        return Some(Event::Property(name, value));
                    }
                    _ => {}
                }
            }
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: the renderer holds an Rc to this, so it is already gone.
        unsafe { (self.api.mpv_terminate_destroy)(self.handle) };
    }
}

pub type GetProcAddress = std::sync::Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

unsafe extern "C" fn get_proc_trampoline(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: ctx points to the `GetProcAddress` passed to Renderer::new.
    unsafe { (*(ctx as *const GetProcAddress))(CStr::from_ptr(name)) as *mut c_void }
}

/// Draws mpv's video into an OpenGL framebuffer.
///
/// Create, use and drop this only while the OpenGL context is current.
pub struct Renderer {
    handle: RenderHandle,
    _update: Box<Notify>,
    _get_proc: Box<GetProcAddress>,
    mpv: std::rc::Rc<Mpv>,
}

impl Renderer {
    /// `notify` is called from another thread when a new frame may be ready.
    pub fn new(
        mpv: std::rc::Rc<Mpv>,
        get_proc: GetProcAddress,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let get_proc = Box::new(get_proc);
        let update: Box<Notify> = Box::new(Box::new(notify));
        let mut init = OpenGlInitParams {
            get_proc_address: get_proc_trampoline,
            ctx: &*get_proc as *const GetProcAddress as *mut c_void,
        };
        let mut params = [
            RenderParam {
                kind: RENDER_PARAM_API_TYPE,
                data: c"opengl".as_ptr() as *mut c_void,
            },
            RenderParam {
                kind: RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&raw mut init).cast(),
            },
            RenderParam {
                kind: 0,
                data: std::ptr::null_mut(),
            },
        ];
        let mut handle = std::ptr::null_mut();
        // SAFETY: the parameters live across the call; the boxes outlive the handle.
        unsafe {
            let code =
                (mpv.api.mpv_render_context_create)(&mut handle, mpv.handle, params.as_mut_ptr());
            mpv.check(code)?;
            let ctx = &*update as *const Notify as *mut c_void;
            (mpv.api.mpv_render_context_set_update_callback)(handle, Some(notify_trampoline), ctx);
        }
        Ok(Self {
            handle,
            _update: update,
            _get_proc: get_proc,
            mpv,
        })
    }

    /// Whether a new frame is waiting to be drawn.
    pub fn frame_ready(&self) -> bool {
        let flags = unsafe { (self.mpv.api.mpv_render_context_update)(self.handle) };
        flags & RENDER_UPDATE_FRAME != 0
    }

    pub fn render(&self, fbo: i32, width: i32, height: i32, internal_format: i32) {
        let mut target = OpenGlFbo {
            fbo,
            w: width,
            h: height,
            internal_format,
        };
        // The interface shares this thread, so never wait for the frame's time.
        let mut block: c_int = 0;
        let mut params = [
            RenderParam {
                kind: RENDER_PARAM_OPENGL_FBO,
                data: (&raw mut target).cast(),
            },
            RenderParam {
                kind: RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&raw mut block).cast(),
            },
            RenderParam {
                kind: 0,
                data: std::ptr::null_mut(),
            },
        ];
        // SAFETY: the parameters live across the call.
        unsafe { (self.mpv.api.mpv_render_context_render)(self.handle, params.as_mut_ptr()) };
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // SAFETY: freed once, before the mpv handle that `mpv` keeps alive.
        unsafe { (self.mpv.api.mpv_render_context_free)(self.handle) };
    }
}
