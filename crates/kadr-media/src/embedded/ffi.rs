//! The subset of the libmpv 2.x C API used by the desktop player.

use std::{
    ffi::{CStr, c_char, c_double, c_int, c_ulong, c_void},
    io,
    path::Path,
    ptr,
};

use libloading::Library;

pub type Handle = *mut c_void;
pub type Render = *mut c_void;

pub const ERROR_OPTION_NOT_FOUND: c_int = -5;

pub const FLAG: c_int = 3;
pub const INT64: c_int = 4;
pub const DOUBLE: c_int = 5;
pub const NODE: c_int = 6;
pub const NODE_ARRAY: c_int = 7;
pub const NODE_MAP: c_int = 8;

#[repr(C)]
#[derive(Clone, Copy)]
pub union NodeValue {
    pub number: c_double,
    pub list: *const NodeList,
}

#[repr(C)]
pub struct Node {
    pub value: NodeValue,
    pub format: c_int,
}

impl Default for Node {
    fn default() -> Self {
        Self {
            value: NodeValue { number: 0. },
            format: 0,
        }
    }
}

#[repr(C)]
pub struct NodeList {
    pub len: c_int,
    pub values: *const Node,
    pub keys: *const *const c_char,
}

impl Node {
    // All pointers belong to the enclosing mpv property result.
    pub unsafe fn list(&self, format: c_int) -> Option<(&NodeList, &[Node])> {
        if self.format != format {
            return None;
        }
        let list = unsafe { self.value.list.as_ref()? };
        let len = usize::try_from(list.len).ok()?;
        let values = if len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(list.values, len) }
        };
        Some((list, values))
    }

    pub unsafe fn field(&self, key: &CStr) -> Option<&Node> {
        let (list, values) = unsafe { self.list(NODE_MAP)? };
        values.iter().enumerate().find_map(|(index, value)| {
            (unsafe { CStr::from_ptr(*list.keys.add(index)) } == key).then_some(value)
        })
    }

    pub fn number(&self) -> Option<f64> {
        if self.format != DOUBLE {
            return None;
        }
        let value = unsafe { self.value.number };
        value.is_finite().then_some(value)
    }
}

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_COMMAND_REPLY: c_int = 5;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const END_FILE_EOF: c_int = 0;

#[repr(C)]
pub struct Event {
    pub id: c_int,
    pub error: c_int,
    pub reply: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct Parameter {
    kind: c_int,
    data: *mut c_void,
}

impl Parameter {
    pub fn new<T>(kind: c_int, data: &mut T) -> Self {
        Self {
            kind,
            data: ptr::from_mut(data).cast(),
        }
    }

    pub fn pointer(kind: c_int, data: *mut c_void) -> Self {
        Self { kind, data }
    }

    pub fn string(kind: c_int, value: &CStr) -> Self {
        Self::pointer(kind, value.as_ptr().cast_mut().cast())
    }

    pub fn end() -> Self {
        Self::pointer(0, ptr::null_mut())
    }
}

pub const API_TYPE: c_int = 1;
pub const BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const SKIP_RENDERING: c_int = 13;
pub const SW_SIZE: c_int = 17;
pub const SW_FORMAT: c_int = 18;
pub const SW_STRIDE: c_int = 19;
pub const SW_POINTER: c_int = 20;
pub const UPDATE_FRAME: u64 = 1;

macro_rules! api {
    ($($field:ident as $symbol:ident: $type:ty),+ $(,)?) => {
        pub struct Api {
            $(pub $field: $type,)+
            _library: Library,
        }

        impl Api {
            pub fn open(path: &Path) -> io::Result<Self> {
                // All function pointers live inside this object, which keeps the
                // exact library they came from loaded for the entire session.
                unsafe {
                    #[cfg(unix)]
                    let library = Library::new(path);
                    #[cfg(windows)]
                    let library = {
                        use libloading::os::windows::{
                            Library as WindowsLibrary, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
                            LOAD_LIBRARY_SEARCH_SYSTEM32,
                        };
                        WindowsLibrary::load_with_flags(
                            std::path::absolute(path)?,
                            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                        )
                        .map(Library::from)
                    };
                    let library = library
                        .map_err(|_| io::Error::other("could not load the Kadr media library"))?;
                    let api = Self {
                        $($field: *library
                            .get::<$type>(concat!(stringify!($symbol), "\0").as_bytes())
                            .map_err(|_| io::Error::other("incompatible Kadr media library"))?,)+
                        _library: library,
                    };
                    if (api.version)() >> 16 != 2 {
                        return Err(io::Error::other("incompatible libmpv client API"));
                    }
                    Ok(api)
                }
            }
        }
    };
}

api! {
    version as mpv_client_api_version: unsafe extern "C" fn() -> c_ulong,
    create as mpv_create: unsafe extern "C" fn() -> Handle,
    initialize as mpv_initialize: unsafe extern "C" fn(Handle) -> c_int,
    destroy as mpv_terminate_destroy: unsafe extern "C" fn(Handle),
    option as mpv_set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    property as mpv_get_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    property_string as mpv_get_property_string: unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char,
    free_node as mpv_free_node_contents: unsafe extern "C" fn(*mut Node),
    free as mpv_free: unsafe extern "C" fn(*mut c_void),
    command as mpv_command_async: unsafe extern "C" fn(Handle, u64, *const *const c_char) -> c_int,
    event as mpv_wait_event: unsafe extern "C" fn(Handle, c_double) -> *const Event,
    render_create as mpv_render_context_create: unsafe extern "C" fn(*mut Render, Handle, *mut Parameter) -> c_int,
    render_update as mpv_render_context_update: unsafe extern "C" fn(Render) -> u64,
    render as mpv_render_context_render: unsafe extern "C" fn(Render, *mut Parameter) -> c_int,
    render_free as mpv_render_context_free: unsafe extern "C" fn(Render),
}

pub fn check(result: c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::other(format!("libmpv error {result}")))
    } else {
        Ok(())
    }
}
