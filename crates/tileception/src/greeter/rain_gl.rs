//! The rain as one element: a small texture with a texel for each quarter of
//! each cell, which a shader draws as the quarters with the gaps between
//! them. Drawn as a rectangle per lit quarter instead, the rain is a couple
//! of thousand draw calls in every frame, and frost draws it once more to
//! blur it; that kept a CPU core busy.

use std::collections::HashMap;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            ImportMem,
            element::{Element, Id, Kind, RenderElement},
            gles::{
                GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType,
            },
            utils::CommitCounter,
        },
    },
    utils::{Buffer as BufferCoords, Physical, Rectangle, Scale, Transform},
};

/// Draws the quarters a texel stands for, cut apart by the gap; two lit
/// quarters side by side are one rectangle, as `rain::quadrants` has them.
const SHADER: &str = r#"#version 100
//_DEFINES_
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D tex;
uniform float alpha;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform vec2 u_quarters;
uniform vec2 u_extent;
uniform float u_gap;

void main() {
    vec2 cell = u_extent / (u_quarters * 0.5);
    vec2 point = v_coords * u_extent;
    vec2 index = floor(point / cell);
    vec2 inner = point - index * cell;
    float half_cell = cell.x * 0.5;
    float edge = u_gap * 0.5;
    float row = inner.y < half_cell ? 0.0 : 1.0;
    float y = inner.y - row * half_cell;
    vec2 base = vec2(index.x * 2.0, index.y * 2.0 + row);
    vec4 left = texture2D(tex, (base + vec2(0.5, 0.5)) / u_quarters);
    vec4 right = texture2D(tex, (base + vec2(1.5, 0.5)) / u_quarters);
    vec4 colour = vec4(0.0);
    if (y >= edge && y < half_cell - edge) {
        if (left.a > 0.0 && right.a > 0.0) {
            if (inner.x >= edge && inner.x < cell.x - edge) {
                colour = left;
            }
        } else if (left.a > 0.0) {
            if (inner.x >= edge && inner.x < half_cell - edge) {
                colour = left;
            }
        } else if (right.a > 0.0) {
            if (inner.x >= half_cell + edge && inner.x < cell.x - edge) {
                colour = right;
            }
        }
    }
    gl_FragColor = colour * alpha;
}
"#;

/// The rain's quarters as premultiplied RGBA, row by row: two texels across
/// and two down for each cell, transparent where a quarter is dark.
#[derive(Debug, Clone, PartialEq)]
pub struct Quarters {
    pub cols: usize,
    pub rows: usize,
    pub rgba: Vec<u8>,
}

impl Quarters {
    pub fn new(cols: usize, rows: usize) -> Quarters {
        Quarters { cols, rows, rgba: vec![0; cols * rows * 16] }
    }

    /// Lights the quarters of cell (`col`, `row`) that `mask` names (1 top
    /// left, 2 top right, 4 bottom left, 8 bottom right) in `colour`.
    pub fn light(&mut self, col: usize, row: usize, mask: u8, colour: [f32; 4]) {
        let texel = colour.map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8);
        // A quarter whose alpha rounds to nothing must still read as lit.
        let texel = [texel[0], texel[1], texel[2], texel[3].max(1)];
        let width = self.cols * 2;
        for (bit, (right, lower)) in [(1, (0, 0)), (2, (1, 0)), (4, (0, 1)), (8, (1, 1))] {
            if mask & bit != 0 {
                let start = ((row * 2 + lower) * width + col * 2 + right) * 4;
                self.rgba[start..start + 4].copy_from_slice(&texel);
            }
        }
    }
}

/// The texture of one output's rain, kept and refilled as it changes.
#[derive(Debug)]
struct Picture {
    element_id: Id,
    commit: CommitCounter,
    texture: GlesTexture,
    quarters: Quarters,
}

/// The shader and each output's rain texture.
#[derive(Debug, Default)]
pub struct RainCache {
    /// `None` until first needed; then the shader, or `None` if it failed.
    program: Option<Option<GlesTexProgram>>,
    outputs: HashMap<String, Picture>,
}

impl RainCache {
    /// The rain of `output` as one element over `geometry`, with gaps of
    /// `gap` physical pixels; `None` when the shader or texture is not
    /// available, and the rain must be drawn another way.
    pub fn element(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &str,
        quarters: Quarters,
        geometry: Rectangle<i32, Physical>,
        gap: f32,
        alpha: f32,
    ) -> Option<RainElement> {
        let program = self
            .program
            .get_or_insert_with(|| compile(renderer).inspect_err(|error| tracing::error!("rain shader: {error}")).ok())
            .clone()?;
        let (width, height) = (quarters.cols as i32 * 2, quarters.rows as i32 * 2);
        if width == 0 || height == 0 {
            return None;
        }
        let picture = match self.outputs.remove(output) {
            Some(mut picture) if picture.quarters.cols == quarters.cols && picture.quarters.rows == quarters.rows => {
                if picture.quarters != quarters {
                    renderer
                        .update_memory(&picture.texture, &quarters.rgba, Rectangle::from_size((width, height).into()))
                        .inspect_err(|error| tracing::warn!("rain texture: {error}"))
                        .ok()?;
                    picture.commit.increment();
                    picture.quarters = quarters;
                }
                picture
            }
            _ => {
                let texture = renderer
                    .import_memory(&quarters.rgba, Fourcc::Abgr8888, (width, height).into(), false)
                    .inspect_err(|error| tracing::warn!("rain texture: {error}"))
                    .ok()?;
                Picture { element_id: Id::new(), commit: CommitCounter::default(), texture, quarters }
            }
        };
        let element = RainElement {
            element_id: picture.element_id.clone(),
            commit: picture.commit,
            texture: picture.texture.clone(),
            program,
            geometry,
            size: (width, height),
            uniforms: vec![
                Uniform::new("u_quarters", [width as f32, height as f32]).into_owned(),
                Uniform::new("u_extent", [geometry.size.w as f32, geometry.size.h as f32]).into_owned(),
                Uniform::new("u_gap", gap).into_owned(),
            ],
            alpha,
        };
        self.outputs.insert(output.to_string(), picture);
        Some(element)
    }
}

fn compile(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, GlesError> {
    renderer.compile_custom_texture_shader(
        SHADER,
        &[
            UniformName::new("u_quarters", UniformType::_2f),
            UniformName::new("u_extent", UniformType::_2f),
            UniformName::new("u_gap", UniformType::_1f),
        ],
    )
}

/// The rain over the whole screen, from [`RainCache::element`].
#[derive(Debug, Clone)]
pub struct RainElement {
    element_id: Id,
    commit: CommitCounter,
    texture: GlesTexture,
    program: GlesTexProgram,
    geometry: Rectangle<i32, Physical>,
    size: (i32, i32),
    uniforms: Vec<Uniform<'static>>,
    alpha: f32,
}

impl Element for RainElement {
    fn id(&self) -> &Id {
        &self.element_id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size((f64::from(self.size.0), f64::from(self.size.1)).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for RainElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            self.alpha,
            Some(&self.program),
            &self.uniforms,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarters_light_their_own_texels() {
        let mut quarters = Quarters::new(2, 1);
        // Cell 1: top right and bottom left.
        quarters.light(1, 0, 2 | 4, [0.5, 0.25, 0.0, 0.5]);
        let texel = |across: usize, down: usize| {
            let start = (down * 4 + across) * 4;
            &quarters.rgba[start..start + 4]
        };
        assert_eq!(texel(3, 0), [128, 64, 0, 128]);
        assert_eq!(texel(2, 1), [128, 64, 0, 128]);
        for (across, down) in [(0, 0), (1, 0), (2, 0), (0, 1), (1, 1), (3, 1)] {
            assert_eq!(texel(across, down), [0, 0, 0, 0]);
        }
    }

    #[test]
    fn a_faint_quarter_still_counts_as_lit() {
        let mut quarters = Quarters::new(1, 1);
        quarters.light(0, 0, 1, [0.0, 0.0, 0.0, 0.001]);
        assert_eq!(quarters.rgba[3], 1);
    }
}
