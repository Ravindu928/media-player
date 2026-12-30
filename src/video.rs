//! Puts mpv's video into a texture that egui can draw.

use std::rc::Rc;
use std::sync::Arc;

use eframe::egui;
use eframe::glow::{self, HasContext as _};

use crate::mpv::{Mpv, Renderer};

pub struct VideoSurface {
    /// `None` once [`Self::destroy`] has run.
    renderer: Option<Renderer>,
    gl: Arc<glow::Context>,
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
    texture_id: Option<egui::TextureId>,
    size: [i32; 2],
}

impl VideoSurface {
    pub fn new(cc: &eframe::CreationContext<'_>, mpv: Rc<Mpv>) -> Result<Self, String> {
        let gl = cc.gl.clone().ok_or("OpenGL is not available")?;
        let get_proc = cc
            .get_proc_address
            .clone()
            .ok_or("OpenGL functions are not available")?;
        // SAFETY: eframe makes the context current while the app is created.
        let driver = unsafe { gl.get_parameter_string(glow::RENDERER) };
        if is_software_renderer(&driver) {
            // mpv's high-quality scaling is too slow without a graphics card,
            // and Mesa's llvmpipe sometimes renders it as a black picture.
            mpv.command(&["apply-profile", "fast"]);
        }
        let ctx = cc.egui_ctx.clone();
        let renderer = Renderer::new(mpv, get_proc, move || ctx.request_repaint())?;
        // SAFETY: eframe makes the context current while the app is created.
        let (framebuffer, texture) = unsafe { (gl.create_framebuffer()?, gl.create_texture()?) };
        Ok(Self {
            renderer: Some(renderer),
            gl,
            framebuffer,
            texture,
            texture_id: None,
            size: [0, 0],
        })
    }

    /// Draws the current frame at `size` pixels if needed, and returns the texture.
    pub fn texture(&mut self, frame: &mut eframe::Frame, size: [i32; 2]) -> egui::TextureId {
        let size = size.map(|v| v.max(1));
        let resized = size != self.size;
        if resized {
            self.resize(size);
        }
        if let Some(renderer) = &self.renderer {
            let new_frame = renderer.frame_ready();
            if new_frame || resized {
                self.reset_gl_state();
                renderer.render(
                    self.framebuffer.0.get() as i32,
                    size[0],
                    size[1],
                    glow::RGBA8 as i32,
                );
                // SAFETY: the context is current. Hand the window back to egui.
                unsafe { self.gl.bind_framebuffer(glow::FRAMEBUFFER, None) };
            }
        }
        *self
            .texture_id
            .get_or_insert_with(|| frame.register_native_glow_texture(self.texture))
    }

    /// mpv expects OpenGL's default state, but egui leaves its own behind.
    fn reset_gl_state(&self) {
        let gl = &self.gl;
        // SAFETY: the context is current. egui sets what it needs before painting.
        unsafe {
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.use_program(None);
        }
    }

    fn resize(&mut self, size: [i32; 2]) {
        self.size = size;
        let gl = &self.gl;
        // SAFETY: the context is current and the objects belong to it.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
            }
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                size[0],
                size[1],
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.texture),
                0,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }

    /// Frees everything while the OpenGL context still exists.
    pub fn destroy(&mut self) {
        if self.renderer.take().is_some() {
            // SAFETY: called from on_exit, where the context is current.
            unsafe {
                self.gl.delete_framebuffer(self.framebuffer);
                self.gl.delete_texture(self.texture);
            }
        }
    }
}

fn is_software_renderer(driver: &str) -> bool {
    let driver = driver.to_lowercase();
    [
        "llvmpipe",
        "softpipe",
        "swiftshader",
        "gdi generic",
        "swrast",
    ]
    .iter()
    .any(|name| driver.contains(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_software_renderers() {
        assert!(is_software_renderer("llvmpipe (LLVM 20.1.2, 256 bits)"));
        assert!(!is_software_renderer("NVIDIA GeForce RTX 3060/PCIe/SSE2"));
    }
}
