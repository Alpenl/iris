//! libmpv render API (OpenGL, Direct3D 11 and software).
//!
//! Rules from render.h that this wrapper relies on:
//! - The update callback may run on any mpv thread and must only signal.
//! - Render calls are serialized; OpenGL additionally requires its context current.
//! - The render context must be freed before the `Mpv` handle is destroyed;
//!   `RenderContext` keeps an `Arc<Mpv>` so the handle outlives it.

use std::ffi::{c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::Arc;

use crate::{Error, Mpv, Result, check, sys};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{MacRenderer, SurfaceFrame};

mod software;
pub use software::SoftwareRenderer;

pub type GetProcAddress =
    unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void;

/// Capability-restricted handle for render context creation and display color management.
#[derive(Clone)]
pub struct RenderHandle(Arc<Mpv>);

impl RenderHandle {
    pub fn new(mpv: Arc<Mpv>) -> Self {
        Self(mpv)
    }

    /// Configure output before creating a render context for this player.
    /// These synchronous calls must not run on an active render thread.
    pub fn set_display_color_target(&self, prim: &str, trc: &str) -> Result<()> {
        self.0.set_property_string("target-prim", prim)?;
        self.0.set_property_string("target-trc", trc)
    }

    /// Queues a display profile change. Safe on an active render thread.
    pub fn set_display_icc_profile(&self, path: &str) -> Result<()> {
        self.0.set_property_string_async("icc-profile", path)
    }
}

type UpdateFn = Box<dyn Fn() + Send + Sync>;

pub struct RenderContext {
    ctx: *mut sys::mpv_render_context,
    update: Option<ptr::NonNull<UpdateFn>>,
    _mpv: Arc<Mpv>,
}

// SAFETY: `mpv_render_context` may be moved between threads as long as render calls are serialized.
unsafe impl Send for RenderContext {}

impl RenderContext {
    pub const UPDATE_FRAME: u64 = sys::MPV_RENDER_UPDATE_FRAME;

    /// Creates an OpenGL render context. The GL context must be current.
    ///
    /// # Safety
    /// `get_proc_address` must resolve GL symbols for the current context.
    /// The caller must also make the same GL context current when dropping the
    /// returned render context.
    pub unsafe fn new_gl(
        mpv: RenderHandle,
        get_proc_address: GetProcAddress,
        proc_ctx: *mut c_void,
    ) -> Result<Self> {
        let mut init = sys::mpv_opengl_init_params {
            get_proc_address: Some(get_proc_address),
            get_proc_address_ctx: proc_ctx,
        };
        let mut advanced: c_int = 1;
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_API_TYPE,
                data: sys::MPV_RENDER_API_TYPE_OPENGL.as_ptr() as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: &mut init as *mut _ as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_ADVANCED_CONTROL,
                data: &mut advanced as *mut c_int as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: the caller supplies a GL context and resolver, and init lives through create.
        unsafe { Self::create(mpv, &mut params, "opengl") }
    }

    /// Creates a D3D11 render context on the caller's independent device.
    ///
    /// # Safety
    /// `device` must be a live ID3D11Device without SINGLETHREADED. Its immediate
    /// context must not be used concurrently with this render context.
    pub unsafe fn new_d3d11(mpv: RenderHandle, device: *mut c_void) -> Result<Self> {
        let mut init = sys::mpv_d3d11_init_params { device };
        let mut advanced: c_int = 1;
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_API_TYPE,
                data: sys::MPV_RENDER_API_TYPE_D3D11.as_ptr() as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_D3D11_INIT_PARAMS,
                data: &mut init as *mut _ as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_ADVANCED_CONTROL,
                data: &mut advanced as *mut _ as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: the caller supplies a compatible D3D11 device and init lives through create.
        unsafe { Self::create(mpv, &mut params, "d3d11") }
    }

    /// # Safety
    /// Parameters must terminate with INVALID and point to valid data for the selected API.
    unsafe fn create(
        mpv: RenderHandle,
        params: &mut [sys::mpv_render_param],
        api: &str,
    ) -> Result<Self> {
        let mut ctx = ptr::null_mut();
        // SAFETY: the client handle is live and the caller guarantees the parameter list.
        let code =
            unsafe { sys::mpv_render_context_create(&mut ctx, mpv.0.raw(), params.as_mut_ptr()) };
        if code < 0 {
            if !ctx.is_null() {
                // SAFETY: Defensive cleanup in case an error also returned a context.
                unsafe { sys::mpv_render_context_free(ctx) };
            }
            return Err(Error {
                code,
                context: format!("mpv_render_context_create({api})"),
            });
        }
        if ctx.is_null() {
            return Err(Error {
                code: -1,
                context: "render context is null".into(),
            });
        }
        Ok(Self {
            ctx,
            update: None,
            _mpv: mpv.0,
        })
    }

    /// # Safety
    /// `texture` must be a non-MSAA, single-mip ID3D11Texture2D render target on
    /// this context's device, and must stay alive until this call returns.
    pub unsafe fn render_d3d11(&self, texture: *mut c_void) -> Result<()> {
        let mut fbo = sys::mpv_d3d11_fbo { tex: texture };
        let mut block: c_int = 0;
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_D3D11_FBO,
                data: &mut fbo as *mut _ as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: &mut block as *mut _ as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: `self.ctx` is valid, `params` is `MPV_RENDER_PARAM_INVALID`-terminated, and the caller
        // guarantees `texture` is a valid D3D11 render target for the duration of the call.
        check(
            unsafe { sys::mpv_render_context_render(self.ctx, params.as_mut_ptr()) },
            || "mpv_render_context_render(d3d11)".into(),
        )
    }

    /// Sets the callback mpv calls when a new frame (or redraw) is wanted.
    /// It runs on an mpv thread: only signal from it, never call mpv.
    pub fn set_update_callback(&mut self, f: impl Fn() + Send + Sync + 'static) {
        unsafe extern "C" fn trampoline(data: *mut c_void) {
            // SAFETY: Registration owns this allocation until mpv replaces the
            // callback under its update lock or synchronously unregisters it.
            let f = unsafe { &*data.cast::<UpdateFn>() };
            if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) {
                // A custom panic payload can itself panic when dropped.
                std::mem::forget(payload);
            }
        }
        let callback: UpdateFn = Box::new(f);
        let data = Box::into_raw(Box::new(callback));
        // SAFETY: `self.ctx` is valid, `trampoline` matches libmpv's C ABI, and `data` stays
        // owned by `self.update` until replaced or dropped after unregistering.
        unsafe {
            sys::mpv_render_context_set_update_callback(self.ctx, Some(trampoline), data.cast())
        };
        if let Some(old) = self.update.replace(ptr::NonNull::new(data).unwrap()) {
            // SAFETY: libmpv has replaced and finished using the previous callback pointer
            // that was created via `Box::into_raw` above.
            unsafe { drop(Box::from_raw(old.as_ptr())) };
        }
    }

    /// Services advanced-control requests and returns `MPV_RENDER_UPDATE_*` flags.
    /// Call after each update notification, including when no drawable is available.
    ///
    /// # Safety
    /// For OpenGL, the context used to create this render context must be current.
    pub unsafe fn update(&self) -> u64 {
        // SAFETY: `self.ctx` is valid and the caller guarantees the OpenGL context if needed.
        unsafe { sys::mpv_render_context_update(self.ctx) }
    }

    /// A redraw or a repeated buffer alone cannot establish first video.
    ///
    /// # Safety
    /// The same context and serialization conditions as update() must hold.
    unsafe fn next_is_video(&self) -> Result<bool> {
        let mut info = sys::mpv_render_frame_info::default();
        let param = sys::mpv_render_param {
            type_: sys::MPV_RENDER_PARAM_NEXT_FRAME_INFO,
            data: (&raw mut info).cast(),
        };
        // SAFETY: info has the ABI of the requested parameter. The call
        // writes it synchronously and the owning context is live.
        check(
            unsafe { sys::mpv_render_context_get_info(self.ctx, param) },
            || "mpv_render_context_get_info(next frame)".into(),
        )?;
        let redraw = sys::MPV_RENDER_FRAME_INFO_REDRAW | sys::MPV_RENDER_FRAME_INFO_REPEAT;
        Ok(info.flags & sys::MPV_RENDER_FRAME_INFO_PRESENT != 0 && info.flags & redraw == 0)
    }

    /// Advances the current frame without drawing to a target. mpv holds the
    /// image for the next redraw. Follow a successful skip with `report_swap`
    /// if the context normally reports frame presentations.
    ///
    /// # Safety
    /// For OpenGL, the same GL context used to create this render context must be current.
    pub unsafe fn skip_frame(&self) -> Result<()> {
        let mut skip: c_int = 1;
        let mut block: c_int = 0;
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_SKIP_RENDERING,
                data: (&mut skip as *mut c_int).cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&mut block as *mut c_int).cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: The caller supplies the matching GL context if required, and
        // the terminated parameters request a skip without any target surface.
        check(
            unsafe { sys::mpv_render_context_render(self.ctx, params.as_mut_ptr()) },
            || "mpv_render_context_render(skip)".into(),
        )
    }

    /// Renders the current frame into the given GL framebuffer.
    ///
    /// # Safety
    /// The GL context used to create this render context must be current, and
    /// the framebuffer must be a valid target in that context.
    pub unsafe fn render_gl(
        &self,
        fbo: i32,
        w: i32,
        h: i32,
        flip_y: bool,
        block_for_target: bool,
    ) -> Result<()> {
        let mut target = sys::mpv_opengl_fbo {
            fbo,
            w,
            h,
            internal_format: 0,
        };
        let mut flip: c_int = flip_y as c_int;
        let mut block: c_int = block_for_target as c_int;
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_OPENGL_FBO,
                data: &mut target as *mut _ as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_FLIP_Y,
                data: &mut flip as *mut c_int as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: &mut block as *mut c_int as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: `self.ctx` is valid and `params` is `MPV_RENDER_PARAM_INVALID`-terminated.
        check(
            unsafe { sys::mpv_render_context_render(self.ctx, params.as_mut_ptr()) },
            || "mpv_render_context_render".into(),
        )
    }

    /// Tells mpv a frame was presented (improves frame timing).
    pub fn report_swap(&self) {
        // SAFETY: `self.ctx` is a valid `mpv_render_context`.
        unsafe { sys::mpv_render_context_report_swap(self.ctx) }
    }
}

impl Drop for RenderContext {
    /// OpenGL callers must keep their GL context current when this runs.
    fn drop(&mut self) {
        // SAFETY: Detaches the update callback before freeing `self.ctx`, while `_mpv`
        // and `self.update` are still alive.
        unsafe {
            sys::mpv_render_context_set_update_callback(self.ctx, None, ptr::null_mut());
            sys::mpv_render_context_free(self.ctx);
        }
        if let Some(callback) = self.update.take() {
            // SAFETY: The update callback was detached and `self.ctx` freed above, so no
            // mpv thread can access `callback` again; reclaim the `Box::into_raw` allocation.
            unsafe { drop(Box::from_raw(callback.as_ptr())) };
        }
    }
}
