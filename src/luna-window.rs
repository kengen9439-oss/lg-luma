//! A video-object export for our own SDL Wayland surface, no other clients.
//! LG's webos-foreign.xml v1. Load the TV's protocol descriptors at runtime
//! because they are optional and are not present in the cross SDK.
use libc::{c_char, c_void};
use sdl2::{sys, video::Window};
use std::{ffi::CStr, ptr};

type Obj = *mut c_void;
type Result<T> = std::result::Result<T, &'static str>;

struct Library(Obj);
impl Library {
    fn load(path: &CStr) -> Result<Self> {
        // SAFETY: only fixed sonames or absolute paths, local symbol visibility.
        let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("Wayland library unavailable");
        }
        Ok(Self(lib))
    }
    fn symbol(&self, name: &CStr) -> Result<Obj> {
        // SAFETY: both inputs outlive this call and the handle owns all symbols.
        let p = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if p.is_null() {
            return Err("missing Wayland API");
        }
        Ok(p)
    }
}
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the last proxies are dropped before the library handles.
        unsafe { libc::dlclose(self.0) };
    }
}

#[derive(Default)]
struct Events {
    compositor: u32,
    foreign: u32,
    window: String,
}
extern "C" fn global(data: Obj, _: Obj, name: u32, interface: *const c_char, version: u32) {
    if interface.is_null() || version == 0 {
        return;
    }
    // SAFETY: data points to the export's stable Box, accessed only while dispatching
    // this private event queue. Wayland strings are valid for the callback duration.
    let events = unsafe { &mut *data.cast::<Events>() };
    match unsafe { CStr::from_ptr(interface) }.to_bytes() {
        b"wl_compositor" => events.compositor = name,
        b"wl_webos_foreign" => events.foreign = name,
        _ => {}
    }
}
extern "C" fn removed(_: Obj, _: Obj, _: u32) {}
extern "C" fn assigned(data: Obj, _: Obj, window: *const c_char, kind: u32) {
    if window.is_null() || kind != 0 {
        return;
    }
    // SAFETY: same lifetime and queue as global.
    let id = unsafe { CStr::from_ptr(window) }.to_bytes();
    if !id.is_empty() && id.len() <= 128 && id.iter().all(u8::is_ascii_graphic) {
        unsafe { &mut *data.cast::<Events>() }.window = String::from_utf8_lossy(id).into_owned();
    }
}
#[repr(C)]
struct RegistryListener {
    global: extern "C" fn(Obj, Obj, u32, *const c_char, u32),
    removed: extern "C" fn(Obj, Obj, u32),
}
static REGISTRY: RegistryListener = RegistryListener { global, removed };
static EXPORTED: extern "C" fn(Obj, Obj, *const c_char, u32) = assigned;

type Construct = unsafe extern "C" fn(Obj, u32, *mut usize, Obj, u32) -> Obj;
type SendArgs = unsafe extern "C" fn(Obj, u32, *mut usize);
type Destroy = unsafe extern "C" fn(Obj);
type Listen = unsafe extern "C" fn(Obj, *const c_void, Obj) -> i32;
type Queue = unsafe extern "C" fn(Obj) -> Obj;
type SetQueue = unsafe extern "C" fn(Obj, Obj);
type SyncQueue = unsafe extern "C" fn(Obj, Obj) -> i32;
macro_rules! api {
    ($lib:expr, $name:expr, $ty:ty) => {{
        let p = $lib.symbol($name)?;
        // SAFETY: each function type matches the named wayland-client-core.h ABI.
        unsafe { std::mem::transmute::<Obj, $ty>(p) }
    }};
}

// This module is built for 32-bit webOS only. wl_argument is one word there.
const _: () = assert!(std::mem::size_of::<usize>() == 4);
pub struct Export {
    queue: Obj,
    owned: Vec<(Obj, bool)>,
    events: Box<Events>,
    construct: Construct,
    send: SendArgs,
    destroy: Destroy,
    free_queue: Destroy,
    _webos: Library,
    _client: Library,
}
impl Drop for Export {
    fn drop(&mut self) {
        // SAFETY: only proxies we allocated, in reverse order. Never destroy
        // SDL's display or surface. Opcode 0 is the designated destructor
        // for region, foreign and exported (registry and compositor are local).
        unsafe {
            for &(object, notify) in self.owned.iter().rev() {
                if notify {
                    (self.send)(object, 0, ptr::null_mut());
                }
                (self.destroy)(object);
            }
            (self.free_queue)(self.queue);
        }
    }
}

impl Export {
    pub fn id(&self) -> &str {
        &self.events.window
    }

    fn create(
        &mut self,
        owner: Obj,
        op: u32,
        desc: Obj,
        args: &mut [usize],
        notify: bool,
    ) -> Result<Obj> {
        // SAFETY: args contains the request's words in XML order, including the
        // placeholder for new_id. Bind only v1 and use v1 requests.
        let object = unsafe { (self.construct)(owner, op, args.as_mut_ptr(), desc, 1) };
        if object.is_null() {
            return Err("cannot create Wayland object");
        }
        self.owned.push((object, notify));
        Ok(object)
    }

    fn bind(&mut self, registry: Obj, name: u32, interface: &CStr, desc: Obj) -> Result<Obj> {
        if name == 0 {
            return Err("no video surface protocol");
        }
        self.create(
            registry,
            0,
            desc,
            &mut [name as usize, interface.as_ptr() as usize, 1, 0],
            interface == c"wl_webos_foreign",
        )
    }

    pub fn new(window: &Window) -> Result<Self> {
        // SDL_syswm.h has a fixed 64 byte tagged union. The generated Rust
        // bindings on a cross host can omit its Wayland field.
        #[repr(C)]
        struct Native {
            version: [u8; 4],
            subsystem: u32,
            handles: [usize; 16],
        }
        let mut info = Native {
            version: [0; 4],
            subsystem: 0,
            handles: [0; 16],
        };
        // SAFETY: C layout, version set by the runtime. Only read the Wayland
        // arm after checking SDL_SYSWM_WAYLAND and non-null display/surface.
        unsafe {
            sys::SDL_GetVersion(info.version.as_mut_ptr().cast());
            if sys::SDL_GetWindowWMInfo(window.raw(), ptr::from_mut(&mut info).cast()) as i32 != 1
                || info.subsystem != 6
                || info.handles[0] == 0
                || info.handles[1] == 0
            {
                return Err("no SDL Wayland window");
            }
        }
        let display = info.handles[0] as Obj;
        let client = Library::load(c"/usr/lib/libwayland-client.so.0")?;
        let webos = Library::load(c"/usr/lib/libwayland-webos-client.so.1")?;
        let registry_desc = client.symbol(c"wl_registry_interface")?;
        let compositor_desc = client.symbol(c"wl_compositor_interface")?;
        let region_desc = client.symbol(c"wl_region_interface")?;
        let foreign_desc = webos.symbol(c"wl_webos_foreign_interface")?;
        let exported_desc = webos.symbol(c"wl_webos_exported_interface")?;
        let listen = api!(client, c"wl_proxy_add_listener", Listen);
        let queue = api!(client, c"wl_display_create_queue", Queue);
        let set_queue = api!(client, c"wl_proxy_set_queue", SetQueue);
        let sync = api!(client, c"wl_display_roundtrip_queue", SyncQueue);
        let construct = api!(
            client,
            c"wl_proxy_marshal_array_constructor_versioned",
            Construct
        );
        let send = api!(client, c"wl_proxy_marshal_array", SendArgs);
        let destroy = api!(client, c"wl_proxy_destroy", Destroy);
        let free_queue = api!(client, c"wl_event_queue_destroy", Destroy);
        // SAFETY: display is owned by the live SDL window on this thread.
        let queue = unsafe { queue(display) };
        if queue.is_null() {
            return Err("no private Wayland queue");
        }
        let mut this = Self {
            queue,
            owned: Vec::new(),
            events: Box::default(),
            construct,
            send,
            destroy,
            free_queue,
            _webos: webos,
            _client: client,
        };
        let registry = this.create(display, 1, registry_desc, &mut [0], false)?;
        let data = ptr::from_mut(this.events.as_mut()).cast();
        // SAFETY: event tables live for the program lifetime. Child proxies
        // inherit the registry's queue, isolated from SDL callbacks.
        unsafe {
            set_queue(registry, queue);
            if listen(registry, ptr::addr_of!(REGISTRY).cast(), data) != 0
                || sync(display, queue) < 0
            {
                return Err("cannot query Wayland registry");
            }
        }
        let compositor = this.bind(
            registry,
            this.events.compositor,
            c"wl_compositor",
            compositor_desc,
        )?;
        let foreign = this.bind(
            registry,
            this.events.foreign,
            c"wl_webos_foreign",
            foreign_desc,
        )?;
        let exported = this.create(
            foreign,
            1,
            exported_desc,
            &mut [0, info.handles[1], 0],
            true,
        )?;
        let source = this.create(compositor, 1, region_desc, &mut [0], true)?;
        let target = this.create(compositor, 1, region_desc, &mut [0], true)?;
        // SAFETY: wl_region.add and wl_webos_exported.set_exported_window.
        // Both regions refer to our own window. The OSD stays fully opaque.
        unsafe {
            if listen(exported, ptr::addr_of!(EXPORTED).cast(), data) != 0 {
                return Err("cannot listen for exported id");
            }
            send(source, 1, [0, 0, 3840, 2160].as_mut_ptr());
            send(target, 1, [0, 0, 1920, 1080].as_mut_ptr());
            send(exported, 1, [source as usize, target as usize].as_mut_ptr());
            if sync(display, queue) < 0 || this.id().is_empty() {
                return Err("window id unavailable");
            }
        }
        Ok(this)
    }
}
