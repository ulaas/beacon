//! GPU pipelines.
//!
//! Each terminal pane is drawn into its own offscreen texture
//! ([`PaneSurface`]). The window frame is then composed in one pass: UI
//! quads, each pane's texture through the post-process shader, then
//! overlay quads on top.

use crate::{
    Instance,
    glyphs::{ATLAS_SIZE, Glyphs},
};
use bytemuck::{Pod, Zeroable};

const PANE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    screen: [f32; 2],
    /// Gamma and contrast for blending glyph coverage.
    text: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PostUniform {
    resolution: [f32; 2],
    time: f32,
    mode: f32,
}

/// Uniforms of a custom (Ghostty / Shadertoy style) shader, in std140 layout.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CustomUniform {
    resolution: [f32; 3],
    time: f32,
    time_delta: f32,
    frame_rate: f32,
    frame: i32,
    _pad: f32,
    mouse: [f32; 4],
    date: [f32; 4],
    cursor: [f32; 4],
    prev_cursor: [f32; 4],
    cursor_color: [f32; 4],
    prev_cursor_color: [f32; 4],
    time_cursor_change: f32,
    _pad2: [f32; 3],
}

/// Wrapped around a user's shader: declares what Ghostty's shaders expect
/// and calls their `mainImage`. Coordinates follow the Shadertoy
/// convention (origin at the bottom-left), so `texture` is redirected
/// through a helper that flips the pane, which we store top-down.
const GLSL_PRELUDE: &str = "#version 450
layout(set = 0, binding = 0, std140) uniform BeaconGlobals {
    vec3 iResolution;
    float iTime;
    float iTimeDelta;
    float iFrameRate;
    int iFrame;
    vec4 iMouse;
    vec4 iDate;
    vec4 iCurrentCursor;
    vec4 iPreviousCursor;
    vec4 iCurrentCursorColor;
    vec4 iPreviousCursorColor;
    float iTimeCursorChange;
};
layout(set = 0, binding = 1) uniform texture2D beacon_tex;
layout(set = 0, binding = 2) uniform sampler beacon_smp;
layout(location = 0) in vec2 beacon_uv;
layout(location = 0) out vec4 beacon_out;
vec4 beacon_sample(vec2 uv) {
    return textureLod(sampler2D(beacon_tex, beacon_smp), vec2(uv.x, 1.0 - uv.y), 0.0);
}
#define iChannel0 sampler2D(beacon_tex, beacon_smp)
#define texture(channel, uv) beacon_sample(uv)
";
const GLSL_POSTLUDE: &str = "
void main() {
    mainImage(beacon_out, vec2(beacon_uv.x, 1.0 - beacon_uv.y) * iResolution.xy);
}
";

/// Whether `source` is a custom shader this renderer can use, without a
/// graphics device: the compiler's complaint when it is not.
pub fn check_custom_shader(source: &str) -> Result<(), String> {
    use wgpu::naga;
    let full = format!("{GLSL_PRELUDE}{source}{GLSL_POSTLUDE}");
    let module = naga::front::glsl::Frontend::default().parse(&naga::front::glsl::Options::from(naga::ShaderStage::Fragment), &full).map_err(|e| format!("{e:?}"))?;
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).map_err(|e| format!("{e:?}"))?;
    Ok(())
}

/// When a shader's picture changes though nothing in the pane does. In
/// order: of several shaders, the greatest is that of them all.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Motion {
    /// Never: what it draws once stays right until the pane changes.
    Still,
    /// For this many seconds after the cursor moved.
    AfterCursor(f32),
    /// All the time.
    Always,
}

impl Motion {
    /// What the source of a shader tells: one that names none of the
    /// inputs that change by themselves draws the same picture each time.
    /// (A name in a comment counts too: that only costs frames.)
    pub fn of(source: &str) -> Motion {
        const CHANGING: [&str; 5] = ["iTime", "iTimeDelta", "iFrameRate", "iFrame", "iDate"];
        let names = source.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
        if names.into_iter().any(|name| CHANGING.contains(&name)) { Motion::Always } else { Motion::Still }
    }

    /// Whether a pane drawn at `time`, whose cursor last moved at
    /// `changed_at`, is to be drawn again for the effect to go on.
    pub fn goes_on(self, time: f32, changed_at: f32) -> bool {
        match self {
            Motion::Still => false,
            Motion::AfterCursor(seconds) => time - changed_at < seconds,
            Motion::Always => true,
        }
    }
}

/// What a custom shader is told about the pane's cursor. Rectangles are
/// x, y of the top-left corner (y measured up from the pane's bottom),
/// width and height, in pixels.
#[derive(Clone, Copy, Debug, Default)]
pub struct CursorInputs {
    pub current: [f32; 4],
    pub previous: [f32; 4],
    pub color: [f32; 4],
    /// Time, on the same clock as `compose`'s `time`, of the last move.
    pub changed_at: f32,
}

/// A growable instance buffer with its own screen-size uniform.
struct Layer {
    globals: wgpu::Buffer,
    bind: wgpu::BindGroup,
    instances: wgpu::Buffer,
    cap: usize,
}

impl Layer {
    fn new(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, atlas: &wgpu::TextureView, sampler: &wgpu::Sampler) -> Self {
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("layer"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(atlas) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            ],
        });
        let cap = 4096;
        Layer { globals, bind, instances: Self::buffer(device, cap), cap }
    }

    fn buffer(device: &wgpu::Device, cap: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: (cap * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, screen: (u32, u32), text: [f32; 2], parts: &[&[Instance]]) {
        let total: usize = parts.iter().map(|p| p.len()).sum();
        if total > self.cap {
            self.cap = total.next_power_of_two();
            self.instances = Self::buffer(device, self.cap);
        }
        let mut offset = 0u64;
        for part in parts {
            queue.write_buffer(&self.instances, offset, bytemuck::cast_slice(part));
            offset += std::mem::size_of_val(*part) as u64;
        }
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&Globals { screen: [screen.0 as f32, screen.1 as f32], text }));
    }
}

/// Offscreen target for one terminal pane.
pub struct PaneSurface {
    layer: Layer,
    view: wgpu::TextureView,
    post_uniform: wgpu::Buffer,
    post_bind: wgpu::BindGroup,
    /// Up to two more textures of the pane's size, made when more than one
    /// custom shader is in use: each shader but the last draws into one,
    /// and the next reads it.
    between: std::cell::RefCell<Vec<(wgpu::TextureView, wgpu::BindGroup)>>,
    size: (u32, u32),
}

impl PaneSurface {
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
}

/// Where and how to composite a pane into the window.
pub struct PaneDraw<'a> {
    pub surface: &'a PaneSurface,
    /// Destination rectangle in window pixels: x, y, w, h.
    pub rect: [f32; 4],
    pub shader: bool,
    pub cursor: CursorInputs,
}

/// A custom shader ready for use: built once to draw into the window,
/// and once to draw into a texture that the next shader reads.
pub struct CustomShader {
    window: wgpu::RenderPipeline,
    between: wgpu::RenderPipeline,
    /// As its source tells; whoever knows the shader better may say so.
    pub motion: Motion,
}

pub struct Renderer {
    cell_pane: wgpu::RenderPipeline,
    cell_window: wgpu::RenderPipeline,
    cell_layout: wgpu::BindGroupLayout,
    post_pipeline: wgpu::RenderPipeline,
    post_layout: wgpu::BindGroupLayout,
    post_shader: wgpu::ShaderModule,
    post_pl: wgpu::PipelineLayout,
    window_format: wgpu::TextureFormat,
    /// The user's shaders, used in place of the built-in effect when there
    /// are any: each is applied to what the one before it drew.
    custom: Vec<CustomShader>,
    text: [f32; 2],
    dual: bool,
    last_time: f32,
    frame: i32,
    atlas: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    ui: Layer,
}

fn uniform_entry(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: vis,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn texture_entries(first: u32) -> [wgpu::BindGroupLayoutEntry; 2] {
    [
        wgpu::BindGroupLayoutEntry {
            binding: first,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: first + 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
    ]
}

/// `clear` is premultiplied RGBA.
fn color_attachment<'a>(view: &'a wgpu::TextureView, clear: [f32; 4]) -> Option<wgpu::RenderPassColorAttachment<'a>> {
    Some(wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 }),
            store: wgpu::StoreOp::Store,
        },
    })
}

impl Renderer {
    pub fn new(device: &wgpu::Device, window_format: wgpu::TextureFormat) -> Self {
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let atlas = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let atlas_view = atlas.create_view(&Default::default());

        let [t0, t1] = texture_entries(1);
        let cell_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cell"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT), t0, t1],
        });
        // Sub-pixel text needs a separate blend weight per colour channel,
        // which is what dual-source blending provides. Without it the
        // shader is built without that output and text stays greyscale.
        let dual = device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING);
        let cell_source = cell_source(dual);
        let blend = if dual {
            let part = |dst| wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: dst, operation: wgpu::BlendOperation::Add };
            wgpu::BlendState { color: part(wgpu::BlendFactor::OneMinusSrc1), alpha: part(wgpu::BlendFactor::OneMinusSrc1Alpha) }
        } else {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        };
        let cell_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cell.wgsl"),
            source: wgpu::ShaderSource::Wgsl(cell_source.into()),
        });
        let cell_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("cell"),
            bind_group_layouts: &[Some(&cell_layout)],
            ..Default::default()
        });
        let attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x2, 3 => Float32x2, 4 => Float32x4, 5 => Uint32, 6 => Float32x4];
        let cell_pipeline = |format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("cell"),
                layout: Some(&cell_pl),
                vertex: wgpu::VertexState {
                    module: &cell_shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Instance>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &attrs,
                    })],
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &cell_shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: Some(blend), write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let cell_pane = cell_pipeline(PANE_FORMAT);
        let cell_window = cell_pipeline(window_format);

        let [p0, p1] = texture_entries(1);
        let post_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::FRAGMENT), p0, p1],
        });
        let post_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("post.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("post.wgsl").into()),
        });
        let post_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post"),
            bind_group_layouts: &[Some(&post_layout)],
            ..Default::default()
        });
        let post_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("post"),
            layout: Some(&post_pl),
            vertex: wgpu::VertexState { module: &post_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &post_shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: window_format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let ui = Layer::new(device, &cell_layout, &atlas_view, &sampler);
        Renderer { cell_pane, cell_window, cell_layout, post_pipeline, post_layout, post_shader, post_pl, window_format, custom: Vec::new(), text: [1.8, 0.5], dual, last_time: 0.0, frame: 0, atlas, atlas_view, sampler, ui }
    }

    /// Build a Ghostty / Shadertoy style GLSL shader (a `mainImage`
    /// function) for use as a pane effect: the compiler's complaint when
    /// it cannot be.
    pub fn compile_custom_shader(&self, device: &wgpu::Device, source: &str) -> Result<CustomShader, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("custom shader"),
            source: wgpu::ShaderSource::Glsl { shader: format!("{GLSL_PRELUDE}{source}{GLSL_POSTLUDE}").into(), stage: wgpu::naga::ShaderStage::Fragment, defines: &[] },
        });
        let pipeline = |format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("custom shader"),
                layout: Some(&self.post_pl),
                vertex: wgpu::VertexState { module: &self.post_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let shader = CustomShader { window: pipeline(self.window_format), between: pipeline(PANE_FORMAT), motion: Motion::of(source) };
        let info = pollster::block_on(module.get_compilation_info());
        let error = pollster::block_on(scope.pop());
        // Prefer the compiler's own messages; line numbers are shifted back
        // past the wrapper so they match the user's file.
        let prelude_lines = GLSL_PRELUDE.lines().count() as u32;
        let messages: Vec<String> = info
            .messages
            .iter()
            .filter(|m| m.message_type == wgpu::CompilationMessageType::Error)
            .map(|m| match &m.location {
                Some(at) if at.line_number > prelude_lines => format!("line {}: {}", at.line_number - prelude_lines, m.message),
                _ => m.message.clone(),
            })
            .collect();
        if !messages.is_empty() {
            return Err(messages.join("\n"));
        }
        if let Some(error) = error {
            return Err(error.to_string());
        }
        Ok(shader)
    }

    /// Use these shaders as the pane effect, one after the other: each
    /// sees what the one before it drew. With none, the built-in effect.
    pub fn set_custom_shaders(&mut self, shaders: Vec<CustomShader>) {
        self.custom = shaders;
    }

    /// Whether this device can draw sub-pixel (LCD) text.
    pub fn subpixel_capable(&self) -> bool {
        self.dual
    }

    /// When the effect in use changes by itself (the built-in one, used
    /// when there is no custom shader, has scanlines that move).
    pub fn motion(&self) -> Motion {
        self.custom.iter().map(|shader| shader.motion).reduce(|a, b| if b > a { b } else { a }).unwrap_or(Motion::Always)
    }

    pub fn has_custom_shader(&self) -> bool {
        !self.custom.is_empty()
    }

    fn pane_target(&self, device: &wgpu::Device, post_uniform: &wgpu::Buffer, size: (u32, u32)) -> (wgpu::TextureView, wgpu::BindGroup) {
        let view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("pane"),
                size: wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: PANE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
            .create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post"),
            layout: &self.post_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: post_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        (view, bind)
    }

    pub fn create_pane(&self, device: &wgpu::Device, size: (u32, u32)) -> PaneSurface {
        let post_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("post uniform"),
            size: std::mem::size_of::<CustomUniform>() as u64, // large enough for either shader kind
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (view, post_bind) = self.pane_target(device, &post_uniform, size);
        PaneSurface { layer: Layer::new(device, &self.cell_layout, &self.atlas_view, &self.sampler), view, post_uniform, post_bind, between: Default::default(), size }
    }

    /// Upload new glyphs. Call once per frame after all instances are built
    /// and before any drawing. Only the rows that changed are sent: all
    /// of them after the atlas started over, a few for a new glyph.
    ///
    /// A frame that found the atlas full is drawn without some glyphs,
    /// and the atlas starts over here: [`Glyphs::generation`] has
    /// changed after this call when instances must be made again.
    pub fn upload_atlas(&mut self, queue: &wgpu::Queue, glyphs: &mut Glyphs) {
        self.text = glyphs.text_blend();
        if let Some(rows) = glyphs.take_dirty() {
            let row_bytes = (ATLAS_SIZE * 4) as usize;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.atlas, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: rows.start, z: 0 }, aspect: wgpu::TextureAspect::All },
                &glyphs.pixels()[rows.start as usize * row_bytes..rows.end as usize * row_bytes],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ATLAS_SIZE * 4), rows_per_image: Some(rows.len() as u32) },
                wgpu::Extent3d { width: ATLAS_SIZE, height: rows.len() as u32, depth_or_array_layers: 1 },
            );
        }
        glyphs.end_frame();
    }

    /// Draw a pane's cells into its offscreen texture, resizing it if needed.
    /// `opacity` applies to the default background only: text and cells
    /// with their own background colour stay solid.
    #[allow(clippy::too_many_arguments)]
    pub fn render_pane(&self, device: &wgpu::Device, queue: &wgpu::Queue, pane: &mut PaneSurface, size: (u32, u32), instances: &[Instance], clear: [f32; 3], opacity: f32) {
        let clear = [clear[0] * opacity, clear[1] * opacity, clear[2] * opacity, opacity];
        let size = (size.0.max(1), size.1.max(1));
        if size != pane.size {
            let (view, bind) = self.pane_target(device, &pane.post_uniform, size);
            pane.view = view;
            pane.post_bind = bind;
            pane.between.get_mut().clear(); // made again at the new size when needed
            pane.size = size;
        }
        pane.layer.upload(device, queue, size, self.text, &[instances]);
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pane"),
                color_attachments: &[color_attachment(&pane.view, clear)],
                ..Default::default()
            });
            pass.set_pipeline(&self.cell_pane);
            pass.set_bind_group(0, &pane.layer.bind, &[]);
            pass.set_vertex_buffer(0, pane.layer.instances.slice(..));
            pass.draw(0..4, 0..instances.len() as u32);
        }
        queue.submit([enc.finish()]);
    }

    /// Draw `quads` alone, over `clear`: a window with no panes in it.
    pub fn draw_ui(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, target: &wgpu::TextureView, target_size: (u32, u32), quads: &[Instance], clear: [f32; 4]) {
        self.ui.upload(device, queue, target_size, self.text, &[quads]);
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("dialog"),
                color_attachments: &[color_attachment(target, clear)],
                ..Default::default()
            });
            pass.set_viewport(0.0, 0.0, target_size.0 as f32, target_size.1 as f32, 0.0, 1.0);
            pass.set_pipeline(&self.cell_window);
            pass.set_bind_group(0, &self.ui.bind, &[]);
            pass.set_vertex_buffer(0, self.ui.instances.slice(..));
            pass.draw(0..4, 0..quads.len() as u32);
        }
        queue.submit([enc.finish()]);
    }

    /// Compose the window: `ui` quads, then panes, then `overlay` quads.
    /// The target starts fully transparent; whatever is drawn decides how
    /// much of the desktop shows through.
    #[allow(clippy::too_many_arguments)]
    pub fn compose(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        target_size: (u32, u32),
        ui: &[Instance],
        panes: &[PaneDraw<'_>],
        overlay: &[Instance],
        time: f32,
    ) {
        self.ui.upload(device, queue, target_size, self.text, &[ui, overlay]);
        let delta = (time - self.last_time).max(0.0);
        self.last_time = time;
        self.frame = self.frame.wrapping_add(1);
        for p in panes {
            let (w, h) = (p.surface.size.0 as f32, p.surface.size.1 as f32);
            if p.shader && !self.custom.is_empty() {
                let u = CustomUniform {
                    resolution: [w, h, 1.0],
                    time,
                    time_delta: delta,
                    frame_rate: if delta > 0.0 { 1.0 / delta } else { 60.0 },
                    frame: self.frame,
                    _pad: 0.0,
                    mouse: [0.0; 4],
                    date: [0.0; 4],
                    cursor: p.cursor.current,
                    prev_cursor: p.cursor.previous,
                    cursor_color: p.cursor.color,
                    prev_cursor_color: p.cursor.color,
                    time_cursor_change: p.cursor.changed_at,
                    _pad2: [0.0; 3],
                };
                queue.write_buffer(&p.surface.post_uniform, 0, bytemuck::bytes_of(&u));
            } else {
                queue.write_buffer(&p.surface.post_uniform, 0, bytemuck::bytes_of(&PostUniform { resolution: [w, h], time, mode: if p.shader { 1.0 } else { 0.0 } }));
            }
        }
        let (tw, th) = (target_size.0 as f32, target_size.1 as f32);
        let mut enc = device.create_command_encoder(&Default::default());
        // With more than one shader, all but the last draw into textures of
        // the pane's size, taking turns at two of them; the last draws into
        // the window, as a single one does.
        let (before, last) = self.custom.split_at(self.custom.len().saturating_sub(1));
        let chained: Vec<_> = panes
            .iter()
            .map(|p| {
                let mut between = p.surface.between.borrow_mut();
                while p.shader && between.len() < before.len().min(2) {
                    between.push(self.pane_target(device, &p.surface.post_uniform, p.surface.size));
                }
                drop(between);
                p.surface.between.borrow()
            })
            .collect();
        for (p, between) in panes.iter().zip(&chained).filter(|(p, _)| p.shader) {
            for (i, shader) in before.iter().enumerate() {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("shader"),
                    color_attachments: &[color_attachment(&between[i % 2].0, [0.0; 4])],
                    ..Default::default()
                });
                pass.set_pipeline(&shader.between);
                pass.set_bind_group(0, if i == 0 { &p.surface.post_bind } else { &between[(i - 1) % 2].1 }, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("window"),
                color_attachments: &[color_attachment(target, [0.0; 4])],
                ..Default::default()
            });
            // The target may be larger than what is drawn: a window's
            // surface kept roomy so that resizing need not remake it.
            pass.set_viewport(0.0, 0.0, tw, th, 0.0, 1.0);
            pass.set_pipeline(&self.cell_window);
            pass.set_bind_group(0, &self.ui.bind, &[]);
            pass.set_vertex_buffer(0, self.ui.instances.slice(..));
            pass.draw(0..4, 0..ui.len() as u32);

            for (p, between) in panes.iter().zip(&chained) {
                pass.set_pipeline(match last.first() {
                    Some(custom) if p.shader => &custom.window,
                    _ => &self.post_pipeline,
                });
                let x = p.rect[0].clamp(0.0, tw);
                let y = p.rect[1].clamp(0.0, th);
                let w = p.rect[2].min(tw - x);
                let h = p.rect[3].min(th - y);
                if w < 1.0 || h < 1.0 {
                    continue;
                }
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                // What the last shader reads: the pane, or what the one before it drew.
                let source = match before.len() {
                    n if n > 0 && p.shader => &between[(n - 1) % 2].1,
                    _ => &p.surface.post_bind,
                };
                pass.set_bind_group(0, source, &[]);
                pass.draw(0..3, 0..1);
            }

            if !overlay.is_empty() {
                pass.set_viewport(0.0, 0.0, tw, th, 0.0, 1.0);
                pass.set_pipeline(&self.cell_window);
                pass.set_bind_group(0, &self.ui.bind, &[]);
                pass.set_vertex_buffer(0, self.ui.instances.slice(..));
                pass.draw(0..4, ui.len() as u32..(ui.len() + overlay.len()) as u32);
            }
        }
        queue.submit([enc.finish()]);
    }
}

/// The cell shader, with or without its second blend output.
fn cell_source(dual: bool) -> String {
    let (keep, drop) = if dual { ("//DUAL ", "//MONO ") } else { ("//MONO ", "//DUAL ") };
    include_str!("cell.wgsl").lines().filter(|l| !l.trim_start().starts_with(drop)).map(|l| l.replacen(keep, "", 1) + "\n").collect()
}

#[cfg(test)]
mod tests {
    use super::Motion;
    use wgpu::naga;

    #[test]
    fn a_shader_moves_when_it_names_an_input_that_does() {
        assert_eq!(Motion::of("float a = iResolution.x + iCurrentCursor.y;"), Motion::Still);
        assert_eq!(Motion::of("float a = sin(iTime*2.0);"), Motion::Always);
        assert_eq!(Motion::of("#define T iTime\nfloat a = T;"), Motion::Always);
        assert_eq!(Motion::of("int a = iFrame;"), Motion::Always);
        // Whole names only: this one stands still between two moves.
        assert_eq!(Motion::of("float a = iTimeCursorChange;"), Motion::Still);
        assert!(Motion::Still < Motion::AfterCursor(0.1) && Motion::AfterCursor(0.1) < Motion::AfterCursor(0.6) && Motion::AfterCursor(9.0) < Motion::Always);
    }

    #[test]
    fn an_effect_of_the_cursor_ends_after_its_time() {
        assert!(!Motion::Still.goes_on(5.0, 5.0) && Motion::Always.goes_on(500.0, 5.0));
        let trail = Motion::AfterCursor(0.35);
        assert!(trail.goes_on(5.0, 5.0) && trail.goes_on(5.3, 5.0) && !trail.goes_on(5.4, 5.0));
    }

    #[test]
    fn the_cell_shader_is_valid_both_ways() {
        for dual in [true, false] {
            let module = naga::front::wgsl::parse_str(&super::cell_source(dual)).unwrap_or_else(|e| panic!("dual {dual}: {e}"));
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).unwrap_or_else(|e| panic!("dual {dual}: {e:?}"));
        }
    }
}
