//! Window pictures drawn much smaller than the window, such as the previews
//! of minimized windows and of views in the bar.
//!
//! The GPU shrinks a texture by reading the 2×2 buffer pixels nearest each
//! screen pixel, so a window drawn at a fourteenth of its size leaves out
//! nearly all of its pixels, and thin strokes such as text come and go.
//! These surfaces are drawn through a texture shader that instead averages
//! a grid of samples spread over the part of the buffer each screen pixel
//! covers, as an image editor does when it makes a thumbnail.

use smithay::{
    backend::renderer::{
        Texture,
        element::{
            Element, Id, Kind, RenderElement, UnderlyingStorage,
            surface::{WaylandSurfaceRenderElement, WaylandSurfaceTexture},
            utils::{CropRenderElement, RescaleRenderElement},
        },
        gles::{GlesError, GlesFrame, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType},
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    utils::{Buffer as BufferCoords, Physical, Point, Rectangle, Scale, Transform},
};

/// The most samples taken along each side of a screen pixel. Each sample
/// already blends two buffer pixels, so a picture shrunk up to twice this
/// is fully covered; one shrunk further still averages most of its pixels.
const MAX_TAPS: u32 = 8;

/// smithay's texture shader, reading the average of a grid of samples.
const SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// Texture coordinates between neighbouring samples.
uniform vec2 u_step;
// Samples along each side, at most 8.
uniform vec2 u_taps;

void main() {
    vec2 start = v_coords - u_step * (u_taps - 1.0) * 0.5;
    vec4 sum = vec4(0.0);
    for (int y = 0; y < 8; y++) {
        if (float(y) >= u_taps.y) break;
        for (int x = 0; x < 8; x++) {
            if (float(x) >= u_taps.x) break;
            sum += texture2D(tex, start + u_step * vec2(float(x), float(y)));
        }
    }
    vec4 color = sum / (u_taps.x * u_taps.y);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * alpha;
#else
    color = color * alpha;
#endif

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// Compiles the shader for `renderer`.
pub fn compile(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, GlesError> {
    renderer.compile_custom_texture_shader(
        SHADER,
        &[UniformName::new("u_step", UniformType::_2f), UniformName::new("u_taps", UniformType::_2f)],
    )
}

type Surface = RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>;

/// One surface of a window, shrunk by averaging.
#[derive(Debug)]
pub struct Shrunk<E> {
    inner: E,
    program: GlesTexProgram,
    uniforms: Vec<Uniform<'static>>,
}

/// A shrunk surface cut to a window's picture, as `Tileception::picture` cuts.
pub type CroppedShrunk = CropRenderElement<Shrunk<Surface>>;

/// A surface after [`shrink`]: averaged, or as it was when it is not made
/// smaller enough to need it or the shader cannot place it.
pub enum Cut {
    Shrunk(Shrunk<Surface>),
    Plain(Surface),
}

/// Scales a client surface about `origin` by `scale`, averaging its pixels
/// when that makes it smaller.
pub fn shrink(
    program: Option<&GlesTexProgram>,
    surface: WaylandSurfaceRenderElement<GlesRenderer>,
    origin: Point<i32, Physical>,
    scale: Scale<f64>,
) -> Cut {
    let texture_size = match surface.texture() {
        WaylandSurfaceTexture::Texture(texture) => Some(texture.size()),
        WaylandSurfaceTexture::SolidColor(_) => None,
    };
    let normal = surface.transform() == Transform::Normal;
    let scaled = RescaleRenderElement::from_element(surface, origin, scale);
    let (Some(program), Some(texture_size)) = (program, texture_size) else { return Cut::Plain(scaled) };
    let src = scaled.src();
    let geometry = scaled.geometry(Scale::from(1.0));
    if !normal || src.size.is_empty() || geometry.is_empty() || texture_size.w <= 0 || texture_size.h <= 0 {
        return Cut::Plain(scaled);
    }
    // Buffer pixels under one screen pixel.
    let footprint = (src.size.w / f64::from(geometry.size.w), src.size.h / f64::from(geometry.size.h));
    let taps = (taps(footprint.0), taps(footprint.1));
    if taps == (1, 1) {
        return Cut::Plain(scaled);
    }
    let step = [
        (footprint.0 / f64::from(taps.0) / f64::from(texture_size.w)) as f32,
        (footprint.1 / f64::from(taps.1) / f64::from(texture_size.h)) as f32,
    ];
    let uniforms = vec![
        Uniform::new("u_step", step).into_owned(),
        Uniform::new("u_taps", [taps.0 as f32, taps.1 as f32]).into_owned(),
    ];
    Cut::Shrunk(Shrunk { inner: scaled, program: program.clone(), uniforms })
}

/// Samples along one side of a screen pixel covering `footprint` buffer
/// pixels: one per two buffer pixels, since each sample blends two.
fn taps(footprint: f64) -> u32 {
    if !footprint.is_finite() {
        return 1;
    }
    ((footprint / 2.0).ceil() as u32).clamp(1, MAX_TAPS)
}

impl<E: Element> Element for Shrunk<E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.inner.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.inner.opaque_regions(scale)
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for Shrunk<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        frame.override_default_tex_program(self.program.clone(), self.uniforms.clone());
        let drawn = self.inner.draw(frame, src, dst, damage, opaque_regions);
        frame.clear_tex_program_override();
        drawn
    }

    // Scanning the buffer out directly would skip the shader.
    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_at_full_size_or_up_to_twice_smaller_takes_one_sample() {
        assert_eq!(taps(0.5), 1);
        assert_eq!(taps(1.0), 1);
        assert_eq!(taps(2.0), 1);
    }

    #[test]
    fn a_smaller_picture_takes_a_sample_per_two_buffer_pixels() {
        assert_eq!(taps(2.1), 2);
        assert_eq!(taps(6.0), 3);
        assert_eq!(taps(14.0), 7);
    }

    #[test]
    fn samples_are_capped() {
        assert_eq!(taps(40.0), MAX_TAPS);
        assert_eq!(taps(f64::INFINITY), 1);
        assert_eq!(taps(f64::NAN), 1);
    }
}
