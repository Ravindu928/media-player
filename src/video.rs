//! Draws decoded pictures into a texture that egui can show.

use std::sync::Arc;

use eframe::egui;
use eframe::glow::{self, HasContext as _};

use crate::engine::{Matrix, VideoFrame};

/// One triangle that covers the whole target, without a vertex buffer.
const VERTEX_SHADER: &str = "
out vec2 place;
void main() {
    vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    place = corner;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}";

const FRAGMENT_SHADER: &str = "
in vec2 place;
out vec4 color;
uniform sampler2D plane_y;
uniform sampler2D plane_u;
uniform sampler2D plane_v;
uniform mat3 to_rgb;
uniform vec3 offset;
uniform int turns;
uniform bool hdr;

// Converts HDR (PQ curve, wide BT.2020 colors) for an ordinary screen.
vec3 tone_map(vec3 v) {
    vec3 p = pow(clamp(v, 0.0, 1.0), vec3(1.0 / 78.84375));
    vec3 light = pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), vec3(1.0 / 0.1593017578125));
    // 1.0 is the white of ordinary video, 203 nits.
    light *= 10000.0 / 203.0;
    light = mat3(1.6605, -0.1246, -0.0182, -0.5876, 1.1329, -0.1006, -0.0728, -0.0083, 1.1187) * light;
    light = max(light, 0.0);
    // Keep the hue while squeezing highlights of up to 1000 nits below white.
    float peak = max(max(light.r, light.g), max(light.b, 1e-6));
    float white = 1000.0 / 203.0;
    float squeezed = peak * (1.0 + peak / (white * white)) / (1.0 + peak);
    return pow(clamp(light * squeezed / peak, 0.0, 1.0), vec3(1.0 / 2.2));
}

void main() {
    vec2 at = place;
    if (turns == 1) at = vec2(place.y, 1.0 - place.x);
    if (turns == 2) at = 1.0 - place;
    if (turns == 3) at = vec2(1.0 - place.y, place.x);
    vec3 yuv = vec3(texture(plane_y, at).r, texture(plane_u, at).r, texture(plane_v, at).r);
    vec3 rgb = to_rgb * (yuv - offset);
    if (hdr) rgb = tone_map(rgb);
    color = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}";

pub struct VideoSurface {
    gl: Arc<glow::Context>,
    program: glow::Program,
    vertices: glow::VertexArray,
    planes: [glow::Texture; 3],
    plane_sizes: [[i32; 2]; 3],
    framebuffer: glow::Framebuffer,
    target: glow::Texture,
    target_id: Option<egui::TextureId>,
    size: [i32; 2],
    /// The picture on display; its pixels are in `planes`.
    current: Option<VideoFrame>,
    outdated: bool,
    destroyed: bool,
}

impl VideoSurface {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        let gl = cc.gl.clone().ok_or("OpenGL is not available")?;
        // SAFETY: eframe makes the context current while the app is created.
        unsafe {
            let program = link_program(&gl)?;
            let vertices = gl.create_vertex_array()?;
            let planes = [
                gl.create_texture()?,
                gl.create_texture()?,
                gl.create_texture()?,
            ];
            let target = gl.create_texture()?;
            for texture in planes.into_iter().chain([target]) {
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                for (name, value) in [
                    (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                    (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                    (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                    (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                ] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
                }
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            let framebuffer = gl.create_framebuffer()?;
            Ok(Self {
                gl,
                program,
                vertices,
                planes,
                plane_sizes: [[0; 2]; 3],
                framebuffer,
                target,
                target_id: None,
                size: [0, 0],
                current: None,
                outdated: false,
                destroyed: false,
            })
        }
    }

    pub fn clear(&mut self) {
        self.current = None;
    }

    pub fn position(&self) -> Option<(f64, f64)> {
        self.current.as_ref().map(|f| (f.position, f.duration))
    }

    /// Sends a picture to the graphics card.
    pub fn set_frame(&mut self, frame: VideoFrame) {
        let gl = &self.gl;
        // SAFETY: the context is current while the interface is drawn, and each
        // plane holds at least stride * height bytes.
        unsafe {
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            for (i, texture) in self.planes.into_iter().enumerate() {
                let picture = &frame.picture;
                let size = [
                    picture.plane_width(i) as i32,
                    picture.plane_height(i) as i32,
                ];
                let pixels = glow::PixelUnpackData::Slice(Some(picture.data(i)));
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, picture.stride(i) as i32);
                if self.plane_sizes[i] == size {
                    gl.tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        0,
                        0,
                        size[0],
                        size[1],
                        glow::RED,
                        glow::UNSIGNED_BYTE,
                        pixels,
                    );
                } else {
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::R8 as i32,
                        size[0],
                        size[1],
                        0,
                        glow::RED,
                        glow::UNSIGNED_BYTE,
                        pixels,
                    );
                    self.plane_sizes[i] = size;
                }
            }
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        self.current = Some(frame);
        self.outdated = true;
    }

    /// The picture, scaled to fit `area`. `None` while there is nothing to show.
    pub fn show(
        &mut self,
        frame: &mut eframe::Frame,
        area: egui::Rect,
        pixels_per_point: f32,
    ) -> Option<(egui::TextureId, egui::Rect)> {
        let aspect = self.current.as_ref()?.aspect();
        let fitted = if area.width() / area.height().max(1.0) > aspect {
            egui::vec2(area.height() * aspect, area.height())
        } else {
            egui::vec2(area.width(), area.width() / aspect)
        };
        let size = [fitted.x, fitted.y].map(|v| ((v * pixels_per_point).round() as i32).max(1));
        if size != self.size {
            self.resize(size);
        }
        if self.outdated {
            self.draw();
        }
        let id = *self
            .target_id
            .get_or_insert_with(|| frame.register_native_glow_texture(self.target));
        Some((id, egui::Rect::from_center_size(area.center(), fitted)))
    }

    fn resize(&mut self, size: [i32; 2]) {
        self.size = size;
        self.outdated = true;
        let gl = &self.gl;
        // SAFETY: the context is current and the objects belong to it.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.target));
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
                Some(self.target),
                0,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }

    fn draw(&mut self) {
        let Some(frame) = &self.current else {
            return;
        };
        self.outdated = false;
        let (matrix, offset) = color_conversion(frame.matrix, frame.full_range);
        let gl = &self.gl;
        // SAFETY: the context is current. egui sets what it needs before
        // painting, so only the bindings are put back.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            gl.viewport(0, 0, self.size[0], self.size[1]);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.use_program(Some(self.program));
            let uniform = |name: &str| gl.get_uniform_location(self.program, name);
            for (i, name) in ["plane_y", "plane_u", "plane_v"].iter().enumerate() {
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.planes[i]));
                gl.uniform_1_i32(uniform(name).as_ref(), i as i32);
            }
            gl.uniform_matrix_3_f32_slice(uniform("to_rgb").as_ref(), false, &matrix);
            gl.uniform_3_f32_slice(uniform("offset").as_ref(), &offset);
            gl.uniform_1_i32(uniform("turns").as_ref(), i32::from(frame.quarter_turns));
            gl.uniform_1_i32(uniform("hdr").as_ref(), i32::from(frame.hdr));
            gl.bind_vertex_array(Some(self.vertices));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            gl.bind_vertex_array(None);
            gl.use_program(None);
            for i in (0..3).rev() {
                gl.active_texture(glow::TEXTURE0 + i);
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }

    /// Frees everything while the OpenGL context still exists.
    pub fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.destroyed = true;
        // SAFETY: called from on_exit, where the context is current.
        unsafe {
            self.gl.delete_program(self.program);
            self.gl.delete_vertex_array(self.vertices);
            self.gl.delete_framebuffer(self.framebuffer);
            for texture in self.planes.into_iter().chain([self.target]) {
                self.gl.delete_texture(texture);
            }
        }
    }
}

/// The matrix (column by column) and offset that turn YUV into RGB.
fn color_conversion(matrix: Matrix, full_range: bool) -> ([f32; 9], [f32; 3]) {
    let (red, blue) = match matrix {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
    };
    let green = 1.0 - red - blue;
    // Most video stores black as 16 and white as 235.
    let (y, c, black) = if full_range {
        (1.0, 1.0, 0.0)
    } else {
        (255.0 / 219.0, 255.0 / 224.0, 16.0 / 255.0)
    };
    let v_to_red = 2.0 * (1.0 - red) * c;
    let u_to_blue = 2.0 * (1.0 - blue) * c;
    let u_to_green = -u_to_blue * blue / green;
    let v_to_green = -v_to_red * red / green;
    (
        [
            y, y, y, 0.0, u_to_green, u_to_blue, v_to_red, v_to_green, 0.0,
        ],
        [black, 128.0 / 255.0, 128.0 / 255.0],
    )
}

/// # Safety
/// The OpenGL context must be current.
unsafe fn link_program(gl: &glow::Context) -> Result<glow::Program, String> {
    let header = if gl.version().is_embedded {
        "#version 300 es\nprecision highp float;\n"
    } else {
        "#version 150\n"
    };
    unsafe {
        let program = gl.create_program()?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, VERTEX_SHADER),
            (glow::FRAGMENT_SHADER, FRAGMENT_SHADER),
        ] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{header}{source}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader));
            }
            gl.attach_shader(program, shader);
            // Only marked for now; it goes away together with the program.
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program));
        }
        Ok(program)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(matrix: Matrix, full_range: bool, yuv: [u8; 3]) -> [i32; 3] {
        let (m, offset) = color_conversion(matrix, full_range);
        let v: Vec<f32> = (0..3)
            .map(|i| f32::from(yuv[i]) / 255.0 - offset[i])
            .collect();
        [0, 1, 2].map(|row| {
            let sum: f32 = (0..3).map(|column| m[column * 3 + row] * v[column]).sum();
            (sum * 255.0).round().clamp(0.0, 255.0) as i32
        })
    }

    #[test]
    fn converts_known_colors() {
        assert_eq!(convert(Matrix::Bt709, false, [16, 128, 128]), [0, 0, 0]);
        assert_eq!(
            convert(Matrix::Bt709, false, [235, 128, 128]),
            [255, 255, 255]
        );
        assert_eq!(
            convert(Matrix::Bt709, true, [255, 128, 128]),
            [255, 255, 255]
        );
        for (matrix, red) in [
            (Matrix::Bt601, [81, 90, 240]),
            (Matrix::Bt709, [63, 102, 240]),
        ] {
            let [r, g, b] = convert(matrix, false, red);
            assert!(r >= 253 && g <= 2 && b <= 2, "{matrix:?}: {r} {g} {b}");
        }
    }
}
