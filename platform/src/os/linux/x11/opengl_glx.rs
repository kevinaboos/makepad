//! Desktop OpenGL 3.3 through GLX, for drivers whose EGL can't give us OpenGL ES 3.0.
//!
//! NVIDIA's 340 driver, the last one for the GeForce 8 to 300 series, is like that: its EGL
//! stops at OpenGL ES 2.0, but its GLX has OpenGL 3.3, which can do everything we need.
//!
//! The rest of the Linux backend reaches the window system through `LibEgl`'s functions, so
//! here we fill in a `LibEgl` that makes the matching GLX calls. What GLX has no match for,
//! like sharing textures as EGL images, stays `None`.

use {
    self::super::{
        super::{
            egl_sys::{self, *},
            gl_sys::{self, GLfloat},
            module_loader::ModuleLoader,
            opengl_cx::OpenglCx,
        },
        x11_sys::{self, Display, XVisualInfo, XID},
    },
    std::{
        cell::Cell,
        ffi::{c_char, c_int, c_ulong, c_void, CStr},
        mem, ptr,
        sync::OnceLock,
    },
};

type GLXContext = *mut c_void;
type GLXFBConfig = *mut c_void;

const GLX_DOUBLEBUFFER: c_int = 5;
const GLX_RED_SIZE: c_int = 8;
const GLX_GREEN_SIZE: c_int = 9;
const GLX_BLUE_SIZE: c_int = 10;
const GLX_DEPTH_SIZE: c_int = 12;
const GLX_X_VISUAL_TYPE: c_int = 0x22;
const GLX_TRUE_COLOR: c_int = 0x8002;
const GLX_VISUAL_ID: c_int = 0x800B;
const GLX_CONTEXT_MAJOR_VERSION_ARB: c_int = 0x2091;
const GLX_CONTEXT_MINOR_VERSION_ARB: c_int = 0x2092;
const GLX_CONTEXT_PROFILE_MASK_ARB: c_int = 0x9126;
const GLX_CONTEXT_CORE_PROFILE_BIT_ARB: c_int = 1;

/// What our `LibEgl`'s functions need, since a plain function can't carry any state.
struct Glx {
    get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    get_config_attrib: unsafe extern "C" fn(*mut Display, GLXFBConfig, c_int, *mut c_int) -> c_int,
    make_current: unsafe extern "C" fn(*mut Display, XID, GLXContext) -> c_int,
    get_current_context: unsafe extern "C" fn() -> GLXContext,
    get_current_drawable: unsafe extern "C" fn() -> XID,
    swap_buffers: unsafe extern "C" fn(*mut Display, XID),
    swap_interval: Option<unsafe extern "C" fn(*mut Display, XID, c_int)>,
    clear_depth: unsafe extern "C" fn(f64),
    /// Never shown. It takes the place of EGL's "no surface". An OpenGL 3 context could
    /// do without any window, but a real window is sure to work with every driver.
    hidden_window: XID,
}

static GLX: OnceLock<Glx> = OnceLock::new();

fn glx() -> &'static Glx {
    GLX.get().expect("create_opengl_cx sets this before it hands out our functions")
}

/// Creates a desktop OpenGL 3.3 context, or says why this driver can't give us one.
pub(super) unsafe fn create_opengl_cx(display: *mut Display) -> Result<OpenglCx, String> {
    let module = ModuleLoader::load("libGL.so.1").map_err(|()| "can't load libGL.so.1")?;
    macro_rules! load {
        ($name:literal) => {
            module.get_symbol($name).map_err(|()| concat!("libGL.so.1 has no ", $name))?
        };
    }
    let query_extensions: unsafe extern "C" fn(*mut Display, c_int) -> *const c_char =
        load!("glXQueryExtensionsString");
    let choose_config: unsafe extern "C" fn(
        *mut Display,
        c_int,
        *const c_int,
        *mut c_int,
    ) -> *mut GLXFBConfig = load!("glXChooseFBConfig");
    let get_visual: unsafe extern "C" fn(*mut Display, GLXFBConfig) -> *mut XVisualInfo =
        load!("glXGetVisualFromFBConfig");
    let get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void =
        load!("glXGetProcAddressARB");

    let screen = x11_sys::XDefaultScreen(display);
    let extensions = query_extensions(display, screen);
    let has_extension = |name: &str| {
        !extensions.is_null()
            && CStr::from_ptr(extensions).to_string_lossy().split_whitespace().any(|it| it == name)
    };
    if !has_extension("GLX_ARB_create_context_profile") {
        return Err("GLX can't create OpenGL 3 contexts".to_string());
    }
    let create_context: Option<
        unsafe extern "C" fn(
            *mut Display,
            GLXFBConfig,
            GLXContext,
            c_int,
            *const c_int,
        ) -> GLXContext,
    > = mem::transmute(get_proc_address(c"glXCreateContextAttribsARB".as_ptr()));
    let create_context = create_context.ok_or("GLX has no glXCreateContextAttribsARB")?;
    let swap_interval = if has_extension("GLX_EXT_swap_control") {
        mem::transmute(get_proc_address(c"glXSwapIntervalEXT".as_ptr()))
    } else {
        None
    };

    let config_attribs = [
        GLX_X_VISUAL_TYPE, GLX_TRUE_COLOR,
        GLX_DOUBLEBUFFER, 1,
        GLX_RED_SIZE, 8,
        GLX_GREEN_SIZE, 8,
        GLX_BLUE_SIZE, 8,
        // Gets us the deepest one there is.
        GLX_DEPTH_SIZE, 16,
        0,
    ];
    let mut count = 0;
    let configs = choose_config(display, screen, config_attribs.as_ptr(), &mut count);
    let mut chosen = None;
    if !configs.is_null() {
        for &config in std::slice::from_raw_parts(configs, count as usize) {
            let visual = get_visual(display, config);
            if visual.is_null() {
                continue;
            }
            let visual_info = *visual;
            x11_sys::XFree(visual.cast());
            // A compositor would show a window with a 32-bit visual as see-through,
            // and most apps clear theirs with a transparent color.
            if visual_info.depth != 32 {
                chosen = Some((config, visual_info));
                break;
            }
        }
        x11_sys::XFree(configs.cast());
    }
    let (config, visual_info) = chosen.ok_or("GLX has no config for our windows")?;

    let context_attribs = [
        GLX_CONTEXT_MAJOR_VERSION_ARB, 3,
        GLX_CONTEXT_MINOR_VERSION_ARB, 3,
        GLX_CONTEXT_PROFILE_MASK_ARB, GLX_CONTEXT_CORE_PROFILE_BIT_ARB,
        0,
    ];
    // If the driver refuses, `x11_error_handler` logs an X11 protocol error too.
    let context = create_context(display, config, ptr::null_mut(), 1, context_attribs.as_ptr());
    if context.is_null() {
        return Err("GLX can't create an OpenGL 3.3 context".to_string());
    }

    let glx = Glx {
        get_proc_address,
        get_config_attrib: load!("glXGetFBConfigAttrib"),
        make_current: load!("glXMakeCurrent"),
        get_current_context: load!("glXGetCurrentContext"),
        get_current_drawable: load!("glXGetCurrentDrawable"),
        swap_buffers: load!("glXSwapBuffers"),
        swap_interval,
        clear_depth: load!("glClearDepth"),
        hidden_window: create_hidden_window(display, screen, &visual_info),
    };
    // `GLX` keeps these functions for good, so the library has to stay as well.
    mem::forget(module);
    if GLX.set(glx).is_err() {
        return Err("already rendering through GLX".to_string());
    }

    let libegl = LibEgl {
        eglCreateWindowSurface: Some(create_window_surface),
        eglDestroySurface: Some(destroy_surface),
        eglGetConfigAttrib: Some(get_config_attrib),
        eglGetError: Some(get_error),
        eglGetProcAddress: Some(egl_get_proc_address),
        eglMakeCurrent: Some(make_current),
        eglSwapBuffers: Some(swap_buffers),
        eglSwapInterval: Some(set_swap_interval),
        ..Default::default()
    };
    let mut opengl_cx = OpenglCx::new(
        libegl,
        display.cast(),
        config,
        context,
        egl_sys::EGL_PLATFORM_X11_EXT,
        display.cast(),
    )?;
    opengl_cx.libgl.is_desktop = true;
    if !opengl_cx.make_current() {
        return Err("GLX can't make its OpenGL 3.3 context current".to_string());
    }
    // OpenGL ES 3.0 always filters across the edges between a cube map's faces.
    (opengl_cx.libgl.glEnable)(gl_sys::TEXTURE_CUBE_MAP_SEAMLESS);
    Ok(opengl_cx)
}

unsafe fn create_hidden_window(display: *mut Display, screen: c_int, visual: &XVisualInfo) -> XID {
    let root = x11_sys::XRootWindow(display, screen);
    let mut attributes: x11_sys::XSetWindowAttributes = mem::zeroed();
    // A window needs both of these if its visual isn't its parent's.
    attributes.colormap =
        x11_sys::XCreateColormap(display, root, visual.visual, x11_sys::AllocNone as c_int);
    attributes.border_pixel = 0;
    x11_sys::XCreateWindow(
        display,
        root,
        0,
        0,
        1,
        1,
        0,
        visual.depth,
        x11_sys::InputOutput,
        visual.visual,
        (x11_sys::CWColormap | x11_sys::CWBorderPixel) as c_ulong,
        &mut attributes,
    )
}

unsafe extern "C" fn egl_get_proc_address(name: *const c_char) -> *mut c_void {
    match CStr::from_ptr(name).to_bytes() {
        b"eglGetCurrentContext" => glx().get_current_context as *mut c_void,
        // Desktop OpenGL only has its own since 4.1.
        b"glClearDepthf" => clear_depthf as *mut c_void,
        _ => (glx().get_proc_address)(name),
    }
}

unsafe extern "C" fn clear_depthf(depth: GLfloat) {
    (glx().clear_depth)(depth.into());
}

unsafe extern "C" fn get_config_attrib(
    display: EGLDisplay,
    config: EGLConfig,
    attribute: EGLint,
    value: *mut EGLint,
) -> EGLBoolean {
    // The only one that creating a window asks for.
    if attribute as u32 != egl_sys::EGL_NATIVE_VISUAL_ID {
        return 0;
    }
    ((glx().get_config_attrib)(display.cast(), config, GLX_VISUAL_ID, value) == 0) as EGLBoolean
}

/// GLX draws on windows directly, so a window is its own surface.
unsafe extern "C" fn create_window_surface(
    _display: EGLDisplay,
    _config: EGLConfig,
    window: EGLNativeWindowType,
    _attribs: *const EGLint,
) -> EGLSurface {
    window as EGLSurface
}

/// The window itself is about to go away, so here we only make sure that it isn't current.
unsafe extern "C" fn destroy_surface(display: EGLDisplay, surface: EGLSurface) -> EGLBoolean {
    let glx = glx();
    if (glx.get_current_drawable)() != surface as XID {
        return 1;
    }
    let context = (glx.get_current_context)();
    (glx.make_current)(display.cast(), glx.hidden_window, context) as EGLBoolean
}

unsafe extern "C" fn make_current(
    display: EGLDisplay,
    surface: EGLSurface,
    _read_surface: EGLSurface,
    context: EGLContext,
) -> EGLBoolean {
    let glx = glx();
    let window = if context.is_null() {
        0
    } else if !surface.is_null() {
        surface as XID
    } else if (glx.get_current_context)() == context {
        // Any window will do then. Every frame asks for this before it draws, so staying on
        // the one we have saves us from switching back and forth.
        return 1;
    } else {
        glx.hidden_window
    };
    (glx.make_current)(display.cast(), window, context) as EGLBoolean
}

/// GLX reports its errors as X11 protocol errors, which `x11_error_handler` logs.
unsafe extern "C" fn get_error() -> EGLint {
    0
}

unsafe extern "C" fn swap_buffers(display: EGLDisplay, surface: EGLSurface) -> EGLBoolean {
    (glx().swap_buffers)(display.cast(), surface as XID);
    1
}

unsafe extern "C" fn set_swap_interval(display: EGLDisplay, interval: EGLint) -> EGLBoolean {
    let Some(swap_interval) = glx().swap_interval else {
        return 0;
    };
    // We get called for every frame, but a window keeps its interval.
    thread_local! {
        static LAST_SET: Cell<(XID, EGLint)> = const { Cell::new((0, 0)) };
    }
    let window = (glx().get_current_drawable)();
    if LAST_SET.replace((window, interval)) != (window, interval) {
        swap_interval(display.cast(), window, interval);
    }
    1
}
