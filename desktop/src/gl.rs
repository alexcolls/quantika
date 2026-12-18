//! Shows a finished picture in a window, through OpenGL for its see-through background.

use std::error::Error;
use std::num::NonZeroU32;

use glow::HasContext;
use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::prelude::{GlSurface, NotCurrentGlContext, PossiblyCurrentGlContext};
use glutin::surface::{Surface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use winit::event_loop::ActiveEventLoop;
use winit::raw_window_handle::HasWindowHandle;
use winit::window::{Window, WindowAttributes};

use crate::paint::Canvas;

pub struct Gl {
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    gl: glow::Context,
    /// The size the surface and the texture have.
    size: (u32, u32),
}

/// A window with a surface to draw on.
pub fn window(
    event_loop: &ActiveEventLoop,
    attributes: WindowAttributes,
) -> Result<(Window, Gl), Box<dyn Error>> {
    let template = ConfigTemplateBuilder::new()
        .with_alpha_size(8)
        .with_transparency(true);
    let (window, config) = DisplayBuilder::new()
        .with_window_attributes(Some(attributes))
        .build(event_loop, template, |configs| {
            configs
                .max_by_key(|config| {
                    let clear = config.supports_transparency().unwrap_or(false);
                    (
                        clear,
                        config.alpha_size() == 8,
                        u8::MAX - config.num_samples(),
                    )
                })
                .expect("the display has a config")
        })?;
    let window = window.ok_or("the display gave no window")?;
    let display = config.display();
    let handle = window.window_handle()?.as_raw();
    let desktop = ContextAttributesBuilder::new().build(Some(handle));
    let embedded = ContextAttributesBuilder::new()
        .with_context_api(ContextApi::Gles(None))
        .build(Some(handle));
    let surface = window.build_surface_attributes(Default::default())?;
    // SAFETY: the handle is the window's, which outlives its surface: `Win` drops it last.
    let (context, surface) = unsafe {
        let context = (display.create_context(&config, &desktop))
            .or_else(|_| display.create_context(&config, &embedded))?;
        (context, display.create_window_surface(&config, &surface)?)
    };
    let context = context.make_current(&surface)?;
    // winit paces the frames. Waiting here would stop every window while one is hidden.
    let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);
    // SAFETY: the context is current, here and in `show`, and the texture and framebuffer bound
    // stay bound, as nothing else draws with it.
    let gl = unsafe {
        let gl = glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name));
        gl.bind_texture(glow::TEXTURE_2D, Some(gl.create_texture()?));
        for filter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, filter, glow::NEAREST as i32);
        }
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(gl.create_framebuffer()?));
        gl
    };
    let size = (0, 0);
    Ok((
        window,
        Gl {
            surface,
            context,
            gl,
            size,
        },
    ))
}

impl Gl {
    /// Shows `canvas`, of which only the rows of pixels `changed` aren't on screen yet.
    pub fn show(
        &mut self,
        window: &Window,
        canvas: &Canvas,
        changed: std::ops::Range<usize>,
    ) -> Result<(), Box<dyn Error>> {
        let (width, height) = (canvas.width as i32, canvas.height as i32);
        self.context.make_current(&self.surface)?;
        let fresh = self.size != (width as u32, height as u32);
        if fresh {
            self.size = (width as u32, height as u32);
            let size = |n: u32| NonZeroU32::new(n).ok_or("an empty window");
            let (width, height) = (size(self.size.0)?, size(self.size.1)?);
            self.surface.resize(&self.context, width, height);
        }
        let gl = &self.gl;
        // SAFETY: see `window`. The slices hold the sizes given: 4 bytes a pixel, whole rows.
        unsafe {
            if fresh {
                let pixels = glow::PixelUnpackData::Slice(Some(canvas.pixels.as_flattened()));
                let (inside, format) = (glow::RGBA8 as i32, glow::RGBA);
                let bytes = glow::UNSIGNED_BYTE;
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    inside,
                    width,
                    height,
                    0,
                    format,
                    bytes,
                    pixels,
                );
                gl.framebuffer_texture_2d(
                    glow::READ_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    gl.get_parameter_texture(glow::TEXTURE_BINDING_2D),
                    0,
                );
            } else if !changed.is_empty() {
                let (from, rows) = (changed.start as i32, changed.len() as i32);
                let part = &canvas.pixels[changed.start * canvas.width..changed.end * canvas.width];
                let pixels = glow::PixelUnpackData::Slice(Some(part.as_flattened()));
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    from,
                    width,
                    rows,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    pixels,
                );
            }
            // Upside down: OpenGL counts rows from the bottom.
            gl.blit_framebuffer(
                0,
                0,
                width,
                height,
                0,
                height,
                width,
                0,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
        }
        window.pre_present_notify();
        self.surface.swap_buffers(&self.context)?;
        Ok(())
    }
}
