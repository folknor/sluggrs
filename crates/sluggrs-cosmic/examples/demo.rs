use std::sync::Arc;
use wgpu::util::DeviceExt;
use winit::{
    application::ApplicationHandler, event::WindowEvent, event_loop::EventLoop, window::Window,
};

// Embedded fonts (always available)
const INTER_VARIABLE: &[u8] = include_bytes!("../../../examples/fonts/InterVariable.ttf");
const ROBOTO_REGULAR: &[u8] = include_bytes!("../../../examples/fonts/Roboto-Regular.ttf");
const ROBOTO_THIN: &[u8] = include_bytes!("../../../examples/fonts/Roboto-Thin.ttf");
const ROBOTO_BOLD: &[u8] = include_bytes!("../../../examples/fonts/Roboto-Bold.ttf");
const CASKAYDIA: &[u8] =
    include_bytes!("../../../examples/fonts/CaskaydiaCoveNerdFont-Regular.ttf");
const RUNES: &[u8] = include_bytes!("../../../examples/fonts/EBH Runes.otf");
const TWEMOJI_COLR: &[u8] = include_bytes!("../../../examples/fonts/TwemojiCOLRv0.ttf");
const NOTO_COLRV1: &[u8] = include_bytes!("../../../examples/fonts/NotoColorEmoji-Regular.ttf");

use sluggrs::{
    Atlas, FontKey, GlyphInstance, OutlineKey, Params, UNBOUNDED_CLIP, VariationKey, glyph_instance,
};

struct App {
    state: Option<RenderState>,
    window: Option<Arc<Window>>,
    warmup_frames: u32,
    enhance: bool,
}

struct RenderState {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    params_buffer: wgpu::Buffer,
    params_bind_group: wgpu::BindGroup,
    texture_bind_group: wgpu::BindGroup,
    instance_buffer: wgpu::Buffer,
    instance_count: u32,
    zoom: f32,
    scroll: [f32; 2],
    dragging: bool,
    last_mouse: [f32; 2],
    gpu_profiler: Option<wgpu_profiler::GpuProfiler>,
}

impl RenderState {
    fn update_params(&self, enhance: bool) {
        let params = Params {
            screen_size: [
                self.config.width as f32 / self.zoom,
                self.config.height as f32 / self.zoom,
            ],
            scroll_offset: self.scroll,
            flags: if enhance { 1 } else { 0 },
            ..Params::default()
        };
        self.queue
            .write_buffer(&self.params_buffer, 0, bytemuck::bytes_of(&params));
    }
}

impl App {
    fn new() -> Self {
        Self {
            state: None,
            window: None,
            warmup_frames: 5,
            enhance: true,
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("sluggrs demo")
                        .with_inner_size(winit::dpi::LogicalSize::new(1200, 900)),
                )
                .expect("failed to create window"),
        );

        let state = pollster::block_on(init_render_state(Arc::clone(&window)));
        self.state = Some(state);
        self.window = Some(window);
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        _window_id: winit::window::WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(state) = &mut self.state {
                    state.config.width = new_size.width.max(1);
                    state.config.height = new_size.height.max(1);
                    state.surface.configure(&state.device, &state.config);
                    state.update_params(self.enhance);

                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(state) = &mut self.state {
                    let scroll = match delta {
                        winit::event::MouseScrollDelta::LineDelta(_, y) => y,
                        winit::event::MouseScrollDelta::PixelDelta(pos) => pos.y as f32 / 50.0,
                    };
                    state.zoom = (state.zoom * (1.0 + scroll * 0.1)).clamp(0.1, 20.0);
                    state.update_params(self.enhance);

                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        physical_key: winit::keyboard::PhysicalKey::Code(key),
                        state: winit::event::ElementState::Pressed,
                        ..
                    },
                ..
            } => {
                if let Some(state) = &mut self.state {
                    let step = 50.0 / state.zoom;
                    match key {
                        winit::keyboard::KeyCode::ArrowUp => state.scroll[1] += step,
                        winit::keyboard::KeyCode::ArrowDown => state.scroll[1] -= step,
                        winit::keyboard::KeyCode::ArrowLeft => state.scroll[0] += step,
                        winit::keyboard::KeyCode::ArrowRight => state.scroll[0] -= step,
                        winit::keyboard::KeyCode::Home => {
                            state.scroll = [0.0, 0.0];
                            state.zoom = 1.0;
                        }
                        winit::keyboard::KeyCode::KeyE => {
                            self.enhance = !self.enhance;
                            eprintln!(
                                "MSAA + stem darkening: {}",
                                if self.enhance { "ON" } else { "OFF" }
                            );
                        }
                        _ => return,
                    }
                    state.update_params(self.enhance);
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput {
                state: btn_state,
                button: winit::event::MouseButton::Left,
                ..
            } => {
                if let Some(state) = &mut self.state {
                    state.dragging = btn_state == winit::event::ElementState::Pressed;
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(state) = &mut self.state {
                    let pos = [position.x as f32, position.y as f32];
                    if state.dragging {
                        let dx = pos[0] - state.last_mouse[0];
                        let dy = pos[1] - state.last_mouse[1];
                        state.scroll[0] += dx / state.zoom;
                        state.scroll[1] += dy / state.zoom;
                        state.update_params(self.enhance);
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                    state.last_mouse = pos;
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(state) = &mut self.state {
                    render(state);
                    // Warmup frames to flush GPU profiler pipeline
                    if self.warmup_frames > 0 {
                        self.warmup_frames -= 1;
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Try to load an optional font from disk (for licensed fonts not in git).
fn try_load_font(path: &str) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

async fn init_render_state(window: Arc<Window>) -> RenderState {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::all(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });

    let surface = instance
        .create_surface(Arc::clone(&window))
        .expect("failed to create surface");

    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await
        .expect("failed to find adapter");

    log::info!("Using adapter: {:?}", adapter.get_info().name);

    let has_timestamps = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
    let has_pass_timestamps = adapter
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES);
    let mut features = wgpu::Features::empty();
    if has_timestamps {
        features |= wgpu::Features::TIMESTAMP_QUERY;
    }
    if has_pass_timestamps {
        features |= wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES;
    }
    if !has_timestamps {
        eprintln!("WARNING: TIMESTAMP_QUERY not supported, GPU profiling disabled");
    } else if !has_pass_timestamps {
        eprintln!(
            "WARNING: TIMESTAMP_QUERY_INSIDE_PASSES not supported, pass-level profiling unavailable"
        );
    }

    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("sluggrs demo device"),
            required_features: features,
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        })
        .await
        .expect("failed to get device");

    let size = window.inner_size();
    let mut config = surface
        .get_default_config(&adapter, size.width.max(1), size.height.max(1))
        .expect("surface not supported");

    // Force sRGB so the shader's linear coverage output gets proper gamma correction.
    // Without this, nvidia surfaces may default to non-sRGB (Bgra8Unorm) which
    // produces washed-out, thin-looking text.
    config.format = config.format.add_srgb_suffix();
    surface.configure(&device, &config);

    let sf = window.scale_factor() as f32;
    eprintln!("Adapter: {:?}", adapter.get_info().name);
    eprintln!("Surface format: {:?}", config.format);
    eprintln!("Physical size: {}x{}", config.width, config.height);
    eprintln!("Scale factor: {sf}");

    // --- Optional licensed fonts (not in git, loaded from disk) ---
    let tisa_data = try_load_font("/home/folk/.local/share/fonts/TisaPro-Regular.otf");
    let berlingske_data =
        try_load_font("/home/folk/.local/share/fonts/BerlingskeSerif-Regular.ttf");

    let white = [1.0, 1.0, 1.0, 1.0];
    let light_gray = [0.75, 0.75, 0.75, 1.0];
    let gold = [0.95, 0.78, 0.2, 1.0];
    let cyan = [0.4, 0.85, 0.9, 1.0];
    let green = [0.5, 0.9, 0.5, 1.0];
    let pink = [0.95, 0.5, 0.65, 1.0];

    let limits = device.limits();
    let mut atlas: Atlas = Atlas::new(
        limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size),
    );
    atlas.begin_frame();
    let mut fonts = std::collections::HashMap::new();
    let mut all_instances = Vec::new();

    let mut add_line = |font_data: &[u8],
                        text: &str,
                        size: f32,
                        x: f32,
                        y: f32,
                        color: [f32; 4],
                        weight: Option<f32>| {
        use skrifa::MetadataProvider;
        let font = skrifa::FontRef::from_index(font_data, 0).expect("demo font");
        let identity = (font_data.as_ptr(), font_data.len());
        let next = FontKey(fonts.len() as u64);
        let key = *fonts.entry(identity).or_insert_with(|| {
            atlas
                .register_font(next, Arc::new(font_data.to_vec()), 0)
                .expect("register demo font");
            next
        });
        let tag = skrifa::Tag::new(b"wght");
        let variation = weight.map_or_else(VariationKey::default, |weight| {
            VariationKey::new(&[(tag, weight)]).expect("demo weight")
        });
        let size = size * sf;
        let settings = weight.map(|weight| (tag, weight));
        let location = font.axes().location(settings);
        let metrics = font.glyph_metrics(skrifa::instance::Size::new(size), &location);
        let cmap = font.charmap();
        let mut x = x * sf;
        for ch in text.chars() {
            let Some(glyph) = cmap.map(ch) else { continue };
            let Some(outline) = OutlineKey::new(key, glyph.to_u32(), variation.clone(), false)
            else {
                continue;
            };
            if let Some(instance) = glyph_instance(
                &atlas.resolve(&outline),
                [x, y * sf],
                size,
                color,
                UNBOUNDED_CLIP,
                0.0,
            ) {
                all_instances.push(instance);
            }
            x += metrics.advance_width(glyph).unwrap_or(size * 0.5);
        }
    };

    let left = 40.0;
    let mut y = 30.0;

    // --- Sizes (Inter Variable, TTF) ---
    add_line(
        INTER_VARIABLE,
        "8px Inter: the quick brown fox jumps over the lazy dog - MSAA target",
        8.0,
        left,
        y,
        light_gray,
        None,
    );
    y += 16.0;

    add_line(
        INTER_VARIABLE,
        "10px Inter: the quick brown fox jumps over the lazy dog",
        10.0,
        left,
        y,
        light_gray,
        None,
    );
    y += 20.0;

    add_line(
        INTER_VARIABLE,
        "12px Inter: the quick brown fox jumps over the lazy dog",
        12.0,
        left,
        y,
        light_gray,
        None,
    );
    y += 24.0;

    add_line(
        INTER_VARIABLE,
        "16px Inter: the quick brown fox jumps over the lazy dog",
        16.0,
        left,
        y,
        white,
        None,
    );
    y += 30.0;

    add_line(
        INTER_VARIABLE,
        "24px Inter: the quick brown fox jumps over the lazy dog",
        24.0,
        left,
        y,
        white,
        None,
    );
    y += 40.0;

    add_line(
        INTER_VARIABLE,
        "48px Inter: Slug GPU text rendering",
        48.0,
        left,
        y,
        white,
        None,
    );
    y += 68.0;

    add_line(INTER_VARIABLE, "72px Inter", 72.0, left, y, gold, None);
    y += 90.0;

    // --- Inter Variable weights (wght axis) ---
    add_line(
        INTER_VARIABLE,
        "24px Inter Thin (wght=100): fine hairline strokes",
        24.0,
        left,
        y,
        light_gray,
        Some(100.0),
    );
    y += 38.0;

    add_line(
        INTER_VARIABLE,
        "24px Inter Light (wght=300): lightweight text",
        24.0,
        left,
        y,
        white,
        Some(300.0),
    );
    y += 38.0;

    add_line(
        INTER_VARIABLE,
        "24px Inter Regular (wght=400): standard weight",
        24.0,
        left,
        y,
        white,
        Some(400.0),
    );
    y += 38.0;

    add_line(
        INTER_VARIABLE,
        "24px Inter Bold (wght=700): heavy strokes",
        24.0,
        left,
        y,
        white,
        Some(700.0),
    );
    y += 38.0;

    add_line(
        INTER_VARIABLE,
        "24px Inter Black (wght=900): maximum weight",
        24.0,
        left,
        y,
        white,
        Some(900.0),
    );
    y += 44.0;

    // --- Weights (Roboto, TTF, separate files per weight) ---
    add_line(
        ROBOTO_THIN,
        "24px Roboto Thin (separate TTF)",
        24.0,
        left,
        y,
        light_gray,
        None,
    );
    y += 38.0;

    add_line(
        ROBOTO_REGULAR,
        "24px Roboto Regular (separate TTF)",
        24.0,
        left,
        y,
        white,
        None,
    );
    y += 38.0;

    add_line(
        ROBOTO_BOLD,
        "24px Roboto Bold (separate TTF): tight joins",
        24.0,
        left,
        y,
        white,
        None,
    );
    y += 44.0;

    // --- Font variety ---
    add_line(
        CASKAYDIA,
        "20px Caskaydia Cove (mono, TTF): fn main() { let x = 42; }",
        20.0,
        left,
        y,
        cyan,
        None,
    );
    y += 36.0;

    if let Some(ref tisa) = tisa_data {
        add_line(
            tisa,
            "22px Tisa Pro (serif, OTF/CFF cubic curves)",
            22.0,
            left,
            y,
            white,
            None,
        );
        y += 38.0;
    }

    if let Some(ref berlingske) = berlingske_data {
        add_line(
            berlingske,
            "22px Berlingske Serif (TTF)",
            22.0,
            left,
            y,
            white,
            None,
        );
        y += 38.0;
    }

    add_line(RUNES, "abcdefghijklm", 36.0, left, y, gold, None);
    y += 14.0;
    add_line(
        INTER_VARIABLE,
        "36px EBH Runes (OTF): decorative outlines",
        14.0,
        left,
        y,
        light_gray,
        None,
    );
    y += 40.0;

    // --- COLRv0 color emoji test ---
    y += 16.0; // extra space - emoji bounds exceed 1em in this font
    add_line(
        TWEMOJI_COLR,
        "\u{1F600}\u{1F60D}\u{1F525}\u{2764}\u{1F680}\u{1F308}\u{1F3B5}\u{2B50}",
        48.0,
        left,
        y,
        white,
        None,
    );
    y += 24.0;
    add_line(
        INTER_VARIABLE,
        "48px Twemoji COLRv0: color vector emoji",
        14.0,
        left,
        y,
        light_gray,
        None,
    );
    y += 40.0;

    // --- COLRv1 gradient emoji test ---
    y += 16.0;
    add_line(
        NOTO_COLRV1,
        "\u{1F600}\u{1F60D}\u{1F525}\u{2764}\u{1F680}\u{1F308}\u{1F3B5}\u{2B50}",
        48.0,
        left,
        y,
        white,
        None,
    );
    y += 24.0;
    add_line(
        INTER_VARIABLE,
        "48px Noto COLRv1: gradient vector emoji",
        14.0,
        left,
        y,
        light_gray,
        None,
    );
    y += 40.0;

    // --- CFF/OTF cubic subdivision test ---
    let nimbus_roman =
        try_load_font("/usr/share/fonts/opentype/urw-base35/NimbusRoman-Regular.otf");
    let nimbus_sans = try_load_font("/usr/share/fonts/opentype/urw-base35/NimbusSans-Regular.otf");
    let urw_bookman = try_load_font("/usr/share/fonts/opentype/urw-base35/URWBookman-Light.otf");
    let zapf_chancery = try_load_font("/usr/share/fonts/opentype/urw-base35/Z003-MediumItalic.otf");

    if let Some(ref font) = nimbus_roman {
        add_line(
            font,
            "24px Nimbus Roman (CFF): Sphinx of black quartz, judge my vow",
            24.0,
            left,
            y,
            white,
            None,
        );
        y += 38.0;
        add_line(
            font,
            "48px Nimbus Roman (CFF): QWERTY &@#",
            48.0,
            left,
            y,
            gold,
            None,
        );
        y += 68.0;
    }

    if let Some(ref font) = nimbus_sans {
        add_line(
            font,
            "24px Nimbus Sans (CFF): Pack my box with five dozen liquor jugs",
            24.0,
            left,
            y,
            white,
            None,
        );
        y += 38.0;
    }

    if let Some(ref font) = urw_bookman {
        add_line(
            font,
            "24px URW Bookman Light (CFF): Curved serifs test",
            24.0,
            left,
            y,
            cyan,
            None,
        );
        y += 38.0;
    }

    if let Some(ref font) = zapf_chancery {
        add_line(
            font,
            "30px Zapf Chancery (CFF italic): Flowing script curves",
            30.0,
            left,
            y,
            pink,
            None,
        );
        y += 48.0;
    }

    // --- Known artifact glyphs (bold-weight curve joins) ---
    add_line(
        INTER_VARIABLE,
        "36px Inter Bold artifact test: a & a & a & a",
        36.0,
        left,
        y,
        pink,
        Some(700.0),
    );
    y += 54.0;

    add_line(
        ROBOTO_BOLD,
        "36px Roboto Bold artifact test: a & a & a & a",
        36.0,
        left,
        y,
        pink,
        None,
    );
    y += 54.0;

    add_line(
        INTER_VARIABLE,
        "60px Inter Bold: & & & a a a",
        60.0,
        left,
        y,
        green,
        Some(700.0),
    );

    let sealed = atlas.seal();
    let glyph_buffer_data = sealed.image;
    let glyph_buffer_data = if glyph_buffer_data.is_empty() {
        &[0; 8]
    } else {
        glyph_buffer_data
    };

    let glyph_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("glyph buffer"),
        contents: glyph_buffer_data,
        usage: wgpu::BufferUsages::STORAGE,
    });

    // --- Shader ---
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("slug shader"),
        source: wgpu::ShaderSource::Wgsl(sluggrs::SIMPLE_SHADER_WGSL.into()),
    });

    // --- Bind group layouts ---
    let params_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("params bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });

    let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("texture bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });

    // --- Buffers + bind groups ---
    let params = Params {
        screen_size: [config.width as f32, config.height as f32],
        scroll_offset: [0.0, 0.0],
        flags: 1, // MSAA+stem darkening on by default
        ..Params::default()
    };
    let params_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("params buffer"),
        contents: bytemuck::bytes_of(&params),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });

    let params_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("params bind group"),
        layout: &params_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: params_buffer.as_entire_binding(),
        }],
    });

    let texture_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("glyph buffer bind group"),
        layout: &texture_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: glyph_buffer.as_entire_binding(),
        }],
    });

    let instance_count = all_instances.len() as u32;
    let instance_data = if all_instances.is_empty() {
        vec![GlyphInstance {
            screen_rect: [0.0; 4],
            color: [0.0; 4],
            glyph_offset: 0,
            cmd_texels: 0,
            clip: UNBOUNDED_CLIP,
            depth: 0.0,
            ppem: 0.0,
        }]
    } else {
        all_instances
    };

    let instance_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("glyph instances"),
        contents: bytemuck::cast_slice(&instance_data),
        usage: wgpu::BufferUsages::VERTEX,
    });

    // --- Pipeline ---
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("slug pipeline layout"),
        bind_group_layouts: &[Some(&params_bgl), Some(&texture_bgl)],
        immediate_size: 0,
    });

    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("slug pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GlyphInstance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &[
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x4,
                        offset: 0,
                        shader_location: 0,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x4,
                        offset: 16,
                        shader_location: 1,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Uint32x2,
                        offset: 32,
                        shader_location: 2,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x2,
                        offset: 40,
                        shader_location: 3,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x4,
                        offset: 48,
                        shader_location: 4,
                    },
                ],
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: config.format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let gpu_profiler = if has_timestamps {
        Some(
            wgpu_profiler::GpuProfiler::new(
                &device,
                wgpu_profiler::GpuProfilerSettings {
                    enable_timer_queries: true,
                    enable_debug_groups: false,
                    max_num_pending_frames: 3,
                },
            )
            .expect("Failed to create GPU profiler"),
        )
    } else {
        None
    };

    RenderState {
        surface,
        device,
        queue,
        config,
        pipeline,
        params_buffer,
        params_bind_group,
        texture_bind_group,
        instance_buffer,
        instance_count,
        zoom: 1.0,
        scroll: [0.0, 0.0],
        dragging: false,
        last_mouse: [0.0, 0.0],
        gpu_profiler,
    }
}

fn render(state: &mut RenderState) {
    let frame = match state.surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
        other => {
            log::error!("Failed to get surface texture: {other:?}");
            return;
        }
    };

    let view = frame
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());

    let mut encoder = state
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("render encoder"),
        });

    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("slug render pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.1,
                        g: 0.1,
                        b: 0.15,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            multiview_mask: None,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });

        // GPU profiling - measures actual fragment shader execution time
        let query = state
            .gpu_profiler
            .as_ref()
            .map(|p| p.begin_query("text_render", &mut pass));

        pass.set_pipeline(&state.pipeline);
        pass.set_bind_group(0, &state.params_bind_group, &[]);
        pass.set_bind_group(1, &state.texture_bind_group, &[]);
        pass.set_vertex_buffer(0, state.instance_buffer.slice(..));
        pass.draw(0..4, 0..state.instance_count);

        if let (Some(profiler), Some(query)) = (&state.gpu_profiler, query) {
            profiler.end_query(&mut pass, query);
        }
    }

    if let Some(profiler) = &mut state.gpu_profiler {
        profiler.resolve_queries(&mut encoder);
    }

    state.queue.submit(std::iter::once(encoder.finish()));

    if let Some(profiler) = &mut state.gpu_profiler {
        let _ = profiler.end_frame();
        if let Some(results) = profiler.process_finished_frame(state.queue.get_timestamp_period()) {
            for r in &results {
                if let Some(time) = &r.time {
                    let ms = (time.end - time.start) * 1000.0;
                    eprintln!("gpu_{}_ms={ms:.3}", r.label);
                }
            }
        }
    }

    state.queue.present(frame);
}

fn main() {
    env_logger::init();

    let event_loop = EventLoop::new().expect("failed to create event loop");
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
    let mut app = App::new();
    let _ = event_loop.run_app(&mut app);
}
