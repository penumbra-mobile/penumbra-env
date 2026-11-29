//! Wayland EGL + OpenGL ES context management for Slint's [`FemtoVGRenderer`].
//!
//! Dynamically loads `libEGL.so.1` and uses `libwayland-egl.so.1` (via `wayland-egl`)
//! so that headless or non-GPU environments can cleanly fall back to CPU `SoftwareRenderer`
//! without link-time failures.

use std::cell::Cell;
use std::ffi::{c_char, c_uint, c_void, CStr};
use std::num::NonZeroU32;
use std::rc::Rc;

use libloading::Library;
use slint::platform::femtovg_renderer::OpenGLInterface;
use wayland_client::backend::ObjectId;
use wayland_egl::WlEglSurface;

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglContext = *mut c_void;
type EglSurface = *mut c_void;
type EglNativeDisplayType = *mut c_void;
type EglNativeWindowType = *mut c_void;
type EglBoolean = c_uint;
type EglEnum = c_uint;
type EglInt = i32;

const EGL_FALSE: EglBoolean = 0;
const EGL_NO_DISPLAY: EglDisplay = std::ptr::null_mut();
const EGL_NO_CONTEXT: EglContext = std::ptr::null_mut();
const EGL_NO_SURFACE: EglSurface = std::ptr::null_mut();

const EGL_ALPHA_SIZE: EglInt = 0x3021;
const EGL_BLUE_SIZE: EglInt = 0x3022;
const EGL_GREEN_SIZE: EglInt = 0x3023;
const EGL_RED_SIZE: EglInt = 0x3024;
const EGL_STENCIL_SIZE: EglInt = 0x3026;
const EGL_SURFACE_TYPE: EglInt = 0x3033;
const EGL_NONE: EglInt = 0x3038;
const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
const EGL_CONTEXT_CLIENT_VERSION: EglInt = 0x3098;
const EGL_WINDOW_BIT: EglInt = 0x0004;
const EGL_OPENGL_ES2_BIT: EglInt = 0x0004;
const EGL_OPENGL_ES_API: EglEnum = 0x30A0;
const EGL_PLATFORM_WAYLAND_KHR: EglEnum = 0x31D8;

struct EglFns {
    _lib: Library,
    gles_lib: Option<Library>,
    get_display: unsafe extern "C" fn(EglNativeDisplayType) -> EglDisplay,
    get_platform_display: Option<
        unsafe extern "C" fn(EglEnum, *mut c_void, *const isize) -> EglDisplay,
    >,
    initialize: unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean,
    terminate: unsafe extern "C" fn(EglDisplay) -> EglBoolean,
    bind_api: unsafe extern "C" fn(EglEnum) -> EglBoolean,
    choose_config:
        unsafe extern "C" fn(EglDisplay, *const EglInt, *mut EglConfig, EglInt, *mut EglInt) -> EglBoolean,
    create_context:
        unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const EglInt) -> EglContext,
    destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
    create_window_surface:
        unsafe extern "C" fn(EglDisplay, EglConfig, EglNativeWindowType, *const EglInt) -> EglSurface,
    destroy_surface: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    make_current:
        unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean,
    swap_buffers: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    swap_interval: unsafe extern "C" fn(EglDisplay, EglInt) -> EglBoolean,
    get_current_surface: unsafe extern "C" fn(EglInt) -> EglSurface,
    get_proc_address: unsafe extern "C" fn(*const c_char) -> *const c_void,
    get_error: unsafe extern "C" fn() -> EglInt,
}

impl EglFns {
    fn load() -> Result<Self, String> {
        // SAFETY: Loading standard system libEGL.so.1 and resolving documented EGL entry points.
        unsafe {
            let lib = Library::new("libEGL.so.1")
                .map_err(|e| format!("Failed to load libEGL.so.1: {e}"))?;

            let get_display = *lib
                .get::<unsafe extern "C" fn(EglNativeDisplayType) -> EglDisplay>(b"eglGetDisplay\0")
                .map_err(|e| format!("Missing eglGetDisplay: {e}"))?;
            let get_proc_address = *lib
                .get::<unsafe extern "C" fn(*const c_char) -> *const c_void>(b"eglGetProcAddress\0")
                .map_err(|e| format!("Missing eglGetProcAddress: {e}"))?;

            let get_platform_display = lib
                .get::<unsafe extern "C" fn(EglEnum, *mut c_void, *const isize) -> EglDisplay>(
                    b"eglGetPlatformDisplay\0",
                )
                .ok()
                .map(|sym| *sym);

            let initialize = *lib
                .get::<unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean>(
                    b"eglInitialize\0",
                )
                .map_err(|e| format!("Missing eglInitialize: {e}"))?;
            let terminate = *lib
                .get::<unsafe extern "C" fn(EglDisplay) -> EglBoolean>(b"eglTerminate\0")
                .map_err(|e| format!("Missing eglTerminate: {e}"))?;
            let bind_api = *lib
                .get::<unsafe extern "C" fn(EglEnum) -> EglBoolean>(b"eglBindAPI\0")
                .map_err(|e| format!("Missing eglBindAPI: {e}"))?;
            let choose_config = *lib
                .get::<unsafe extern "C" fn(
                    EglDisplay,
                    *const EglInt,
                    *mut EglConfig,
                    EglInt,
                    *mut EglInt,
                ) -> EglBoolean>(b"eglChooseConfig\0")
                .map_err(|e| format!("Missing eglChooseConfig: {e}"))?;
            let create_context = *lib
                .get::<unsafe extern "C" fn(
                    EglDisplay,
                    EglConfig,
                    EglContext,
                    *const EglInt,
                ) -> EglContext>(b"eglCreateContext\0")
                .map_err(|e| format!("Missing eglCreateContext: {e}"))?;
            let destroy_context = *lib
                .get::<unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean>(
                    b"eglDestroyContext\0",
                )
                .map_err(|e| format!("Missing eglDestroyContext: {e}"))?;
            let create_window_surface = *lib
                .get::<unsafe extern "C" fn(
                    EglDisplay,
                    EglConfig,
                    EglNativeWindowType,
                    *const EglInt,
                ) -> EglSurface>(b"eglCreateWindowSurface\0")
                .map_err(|e| format!("Missing eglCreateWindowSurface: {e}"))?;
            let destroy_surface = *lib
                .get::<unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean>(
                    b"eglDestroySurface\0",
                )
                .map_err(|e| format!("Missing eglDestroySurface: {e}"))?;
            let make_current = *lib
                .get::<unsafe extern "C" fn(
                    EglDisplay,
                    EglSurface,
                    EglSurface,
                    EglContext,
                ) -> EglBoolean>(b"eglMakeCurrent\0")
                .map_err(|e| format!("Missing eglMakeCurrent: {e}"))?;
            let swap_buffers = *lib
                .get::<unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean>(
                    b"eglSwapBuffers\0",
                )
                .map_err(|e| format!("Missing eglSwapBuffers: {e}"))?;
            let swap_interval = *lib
                .get::<unsafe extern "C" fn(EglDisplay, EglInt) -> EglBoolean>(b"eglSwapInterval\0")
                .map_err(|e| format!("Missing eglSwapInterval: {e}"))?;
            let get_current_surface = *lib
                .get::<unsafe extern "C" fn(EglInt) -> EglSurface>(b"eglGetCurrentSurface\0")
                .map_err(|e| format!("Missing eglGetCurrentSurface: {e}"))?;
            let get_error = *lib
                .get::<unsafe extern "C" fn() -> EglInt>(b"eglGetError\0")
                .map_err(|e| format!("Missing eglGetError: {e}"))?;

            let gles_lib = Library::new("libGLESv2.so.2").ok();

            Ok(Self {
                _lib: lib,
                gles_lib,
                get_display,
                get_platform_display,
                initialize,
                terminate,
                bind_api,
                choose_config,
                create_context,
                destroy_context,
                create_window_surface,
                destroy_surface,
                make_current,
                swap_buffers,
                swap_interval,
                get_current_surface,
                get_proc_address,
                get_error,
            })
        }
    }
}

/// Shared Wayland EGL display and OpenGL ES 2/3 context for all layer-shell windows.
pub struct EglDisplayContext {
    fns: EglFns,
    display: EglDisplay,
    config: EglConfig,
    context: EglContext,
}

impl EglDisplayContext {
    /// Initializes an EGL display and ARGB8888-capable GLES context from a raw `wl_display` pointer.
    pub fn new(wl_display_ptr: *mut c_void) -> Result<Rc<Self>, String> {
        if wl_display_ptr.is_null() {
            return Err("wl_display pointer is null".to_string());
        }
        if !wayland_egl::is_available() {
            return Err("libwayland-egl.so is not available".to_string());
        }

        let fns = EglFns::load()?;

        // SAFETY: wl_display_ptr is a live Wayland display pointer owned by Connection.
        unsafe {
            let display = if let Some(get_platform_display) = fns.get_platform_display {
                let dpy = get_platform_display(
                    EGL_PLATFORM_WAYLAND_KHR,
                    wl_display_ptr,
                    std::ptr::null(),
                );
                if dpy == EGL_NO_DISPLAY {
                    (fns.get_display)(wl_display_ptr)
                } else {
                    dpy
                }
            } else {
                (fns.get_display)(wl_display_ptr)
            };

            if display == EGL_NO_DISPLAY {
                return Err(format!("eglGetDisplay failed (err=0x{:x})", (fns.get_error)()));
            }

            let mut major = 0;
            let mut minor = 0;
            if (fns.initialize)(display, &mut major, &mut minor) == EGL_FALSE {
                return Err(format!(
                    "eglInitialize failed (err=0x{:x})",
                    (fns.get_error)()
                ));
            }

            if (fns.bind_api)(EGL_OPENGL_ES_API) == EGL_FALSE {
                (fns.terminate)(display);
                return Err(format!("eglBindAPI(GLES) failed (err=0x{:x})", (fns.get_error)()));
            }

            // Require 8-bit alpha (transparent layer surfaces) and 8-bit stencil (FemtoVG path fills).
            let config_attribs = [
                EGL_SURFACE_TYPE,
                EGL_WINDOW_BIT,
                EGL_RED_SIZE,
                8,
                EGL_GREEN_SIZE,
                8,
                EGL_BLUE_SIZE,
                8,
                EGL_ALPHA_SIZE,
                8,
                EGL_STENCIL_SIZE,
                8,
                EGL_RENDERABLE_TYPE,
                EGL_OPENGL_ES2_BIT,
                EGL_NONE,
            ];

            let mut config: EglConfig = std::ptr::null_mut();
            let mut num_configs: EglInt = 0;
            if (fns.choose_config)(
                display,
                config_attribs.as_ptr(),
                &mut config,
                1,
                &mut num_configs,
            ) == EGL_FALSE
                || num_configs == 0
                || config.is_null()
            {
                (fns.terminate)(display);
                return Err(format!(
                    "eglChooseConfig(RGBA8888/GLES2) failed (num={}, err=0x{:x})",
                    num_configs,
                    (fns.get_error)()
                ));
            }

            let ctx_attribs = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
            let context =
                (fns.create_context)(display, config, EGL_NO_CONTEXT, ctx_attribs.as_ptr());
            if context == EGL_NO_CONTEXT {
                (fns.terminate)(display);
                return Err(format!(
                    "eglCreateContext(GLES2) failed (err=0x{:x})",
                    (fns.get_error)()
                ));
            }

            log::info!(
                "Initialized Wayland EGL {}.{} context (RGBA8888 alpha-enabled)",
                major,
                minor
            );

            Ok(Rc::new(Self {
                fns,
                display,
                config,
                context,
            }))
        }
    }
}

impl Drop for EglDisplayContext {
    fn drop(&mut self) {
        // SAFETY: Display and context were created by EGL in EglDisplayContext::new.
        unsafe {
            let _ = (self.fns.make_current)(
                self.display,
                EGL_NO_SURFACE,
                EGL_NO_SURFACE,
                EGL_NO_CONTEXT,
            );
            let _ = (self.fns.destroy_context)(self.display, self.context);
            let _ = (self.fns.terminate)(self.display);
        }
    }
}

/// Per-window Wayland EGL surface implementing Slint's [`OpenGLInterface`].
pub struct EglWindowContext {
    display_ctx: Rc<EglDisplayContext>,
    wl_egl_surface: WlEglSurface,
    egl_surface: Cell<EglSurface>,
    swap_interval_configured: Cell<bool>,
    size: Cell<(i32, i32)>,
}

impl EglWindowContext {
    /// Creates an EGL window surface bound to the given `wl_surface` object ID.
    pub fn new(
        display_ctx: Rc<EglDisplayContext>,
        wl_surface_id: ObjectId,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let w = width.max(1) as i32;
        let h = height.max(1) as i32;
        let wl_egl_surface = WlEglSurface::new(wl_surface_id, w, h)
            .map_err(|e| format!("WlEglSurface::new failed: {e}"))?;

        // SAFETY: wl_egl_surface.ptr() is a valid wl_egl_window for the lifetime of wl_egl_surface.
        let egl_surface = unsafe {
            (display_ctx.fns.create_window_surface)(
                display_ctx.display,
                display_ctx.config,
                wl_egl_surface.ptr() as EglNativeWindowType,
                std::ptr::null(),
            )
        };

        if egl_surface == EGL_NO_SURFACE {
            return Err(format!(
                "eglCreateWindowSurface failed (err=0x{:x})",
                unsafe { (display_ctx.fns.get_error)() }
            ));
        }

        let ctx = Self {
            display_ctx,
            wl_egl_surface,
            egl_surface: Cell::new(egl_surface),
            swap_interval_configured: Cell::new(false),
            size: Cell::new((w, h)),
        };

        // Validate that the GL context is genuinely usable before handing it to FemtoVG/glow
        // (prevents glow from panicking if Mesa failed to bind a valid GLES context).
        ctx.ensure_current().map_err(|e| e.to_string())?;
        let gl_get_string_ptr = ctx.get_proc_address(c"glGetString");
        if gl_get_string_ptr.is_null() {
            return Err("glGetString symbol is null".to_string());
        }
        // SAFETY: glGetString is a standard GLES2 entry point taking GLenum and returning *const u8.
        let gl_version = unsafe {
            let gl_get_string: unsafe extern "C" fn(c_uint) -> *const c_char =
                std::mem::transmute(gl_get_string_ptr);
            let ptr = gl_get_string(0x1F02 /* GL_VERSION */);
            if ptr.is_null() {
                None
            } else {
                Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
            }
        };
        let Some(gl_version) = gl_version else {
            return Err("glGetString(GL_VERSION) returned null".to_string());
        };
        log::info!("EGL/GLES2 context verified: {}", gl_version);

        Ok(ctx)
    }

    /// Resizes the underlying `wl_egl_window` and recreates the `EGLSurface` if dimensions changed
    /// so Mesa immediately allocates buffers at the new physical size on the current frame.
    pub fn ensure_size(&self, width: u32, height: u32) {
        let w = width.max(1) as i32;
        let h = height.max(1) as i32;
        if self.size.get() != (w, h) {
            unsafe {
                const EGL_DRAW: EglInt = 0x3059;
                let cur = (self.display_ctx.fns.get_current_surface)(EGL_DRAW);
                let old = self.egl_surface.get();
                if cur == old {
                    let _ = (self.display_ctx.fns.make_current)(
                        self.display_ctx.display,
                        EGL_NO_SURFACE,
                        EGL_NO_SURFACE,
                        EGL_NO_CONTEXT,
                    );
                }
                if old != EGL_NO_SURFACE {
                    let _ = (self.display_ctx.fns.destroy_surface)(self.display_ctx.display, old);
                }
                self.wl_egl_surface.resize(w, h, 0, 0);
                let new_surf = (self.display_ctx.fns.create_window_surface)(
                    self.display_ctx.display,
                    self.display_ctx.config,
                    self.wl_egl_surface.ptr() as EglNativeWindowType,
                    std::ptr::null(),
                );
                if new_surf != EGL_NO_SURFACE {
                    self.egl_surface.set(new_surf);
                    self.swap_interval_configured.set(false);
                }
            }
            self.size.set((w, h));
        }
    }
}

impl Drop for EglWindowContext {
    fn drop(&mut self) {
        // SAFETY: Destroy EGLSurface before WlEglSurface drops.
        unsafe {
            const EGL_DRAW: EglInt = 0x3059;
            let surf = self.egl_surface.get();
            if (self.display_ctx.fns.get_current_surface)(EGL_DRAW) == surf {
                let _ = (self.display_ctx.fns.make_current)(
                    self.display_ctx.display,
                    EGL_NO_SURFACE,
                    EGL_NO_SURFACE,
                    EGL_NO_CONTEXT,
                );
            }
            if surf != EGL_NO_SURFACE {
                let _ = (self.display_ctx.fns.destroy_surface)(self.display_ctx.display, surf);
            }
        }
    }
}

// SAFETY: Forwards OpenGL context binding, buffer swaps, resizing, and symbol lookup to libEGL.
unsafe impl OpenGLInterface for EglWindowContext {
    fn ensure_current(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // SAFETY: display, egl_surface, and context are valid for the lifetime of self.
        unsafe {
            let surf = self.egl_surface.get();
            let ok = (self.display_ctx.fns.make_current)(
                self.display_ctx.display,
                surf,
                surf,
                self.display_ctx.context,
            );
            if ok == EGL_FALSE {
                let err = (self.display_ctx.fns.get_error)();
                return Err(format!("eglMakeCurrent failed (err=0x{err:x})").into());
            }
            if !self.swap_interval_configured.get() {
                // Frame pacing is driven by wl_surface.frame() callbacks in Calloop;
                // interval 0 prevents eglSwapBuffers from blocking the Wayland event loop.
                let _ = (self.display_ctx.fns.swap_interval)(self.display_ctx.display, 0);
                self.swap_interval_configured.set(true);
            }
        }
        Ok(())
    }

    fn swap_buffers(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // SAFETY: display and egl_surface are valid and current.
        unsafe {
            let surf = self.egl_surface.get();
            let ok = (self.display_ctx.fns.swap_buffers)(self.display_ctx.display, surf);
            if ok == EGL_FALSE {
                let err = (self.display_ctx.fns.get_error)();
                return Err(format!("eglSwapBuffers failed (err=0x{err:x})").into());
            }
        }
        Ok(())
    }

    fn resize(
        &self,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.ensure_size(width.get(), height.get());
        Ok(())
    }

    fn get_proc_address(&self, name: &CStr) -> *const std::ffi::c_void {
        // SAFETY: name is a valid NUL-terminated CStr.
        unsafe {
            let ptr = (self.display_ctx.fns.get_proc_address)(name.as_ptr());
            if !ptr.is_null() {
                return ptr;
            }
            if let Some(ref gles) = self.display_ctx.fns.gles_lib {
                if let Ok(sym) = gles.get::<unsafe extern "C" fn()>(name.to_bytes_with_nul()) {
                    return *sym as *const std::ffi::c_void;
                }
            }
            std::ptr::null()
        }
    }
}

/// Cloneable handle to an [`EglWindowContext`] for sharing between `FemtoVGRenderer` and `LayerWindow`.
#[derive(Clone)]
pub struct SharedEglWindowContext(pub Rc<EglWindowContext>);

// SAFETY: Delegates OpenGLInterface methods to the shared EglWindowContext.
unsafe impl OpenGLInterface for SharedEglWindowContext {
    fn ensure_current(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.0.ensure_current()
    }

    fn swap_buffers(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.0.swap_buffers()
    }

    fn resize(
        &self,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.0.resize(width, height)
    }

    fn get_proc_address(&self, name: &CStr) -> *const std::ffi::c_void {
        self.0.get_proc_address(name)
    }
}
