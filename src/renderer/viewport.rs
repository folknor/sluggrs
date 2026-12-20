use crate::renderer::gpu_cache::{Cache, Params};
use crate::renderer::types::{ColorMode, Resolution};

use wgpu::{BindGroup, Buffer, BufferUsages, Device, Queue};

#[derive(Debug)]
pub struct Viewport {
    params: Params,
    params_buffers: [Buffer; 2],
    bind_groups: [BindGroup; 2],
}

impl Viewport {
    pub fn new(device: &Device, cache: &Cache) -> Self {
        let params = Params {
            screen_size: [0.0, 0.0],
            scroll_offset: [0.0, 0.0],
            flags: crate::SMALL_SIZE_AA,
            ..Params::default()
        };

        let params_buffers = std::array::from_fn(|index| {
            let mut initial = params;
            if index == 1 {
                initial.flags |= crate::DECODE_PALETTE;
            }
            wgpu::util::DeviceExt::create_buffer_init(
                device,
                &wgpu::util::BufferInitDescriptor {
                    label: Some("sluggrs params"),
                    contents: bytemuck::bytes_of(&initial),
                    usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                },
            )
        });
        let bind_groups =
            std::array::from_fn(|i| cache.create_uniforms_bind_group(device, &params_buffers[i]));
        Self {
            params,
            params_buffers,
            bind_groups,
        }
    }

    fn upload(&self, queue: &Queue) {
        let mut web = self.params;
        web.flags |= crate::DECODE_PALETTE;
        for (buffer, params) in self.params_buffers.iter().zip([self.params, web]) {
            queue.write_buffer(buffer, 0, bytemuck::bytes_of(&params));
        }
    }

    pub(crate) fn bind_group_for(&self, mode: ColorMode) -> &BindGroup {
        &self.bind_groups[usize::from(mode == ColorMode::Web)]
    }

    pub fn update(&mut self, queue: &Queue, resolution: Resolution) {
        let new_size = [resolution.width as f32, resolution.height as f32];
        if self.params.screen_size != new_size {
            self.params.screen_size = new_size;
            self.upload(queue);
        }
    }

    /// The bind group for the viewport/params uniform buffer.
    /// Shared with the raster fallback pipeline.
    pub fn bind_group(&self) -> &BindGroup {
        &self.bind_groups[0]
    }

    /// The raw params flags, so an offscreen pass (a shadow mask) can be
    /// encoded with the same coverage behaviour as the screen.
    pub(crate) fn flags(&self) -> u32 {
        self.params.flags
    }

    pub fn resolution(&self) -> Resolution {
        Resolution {
            width: self.params.screen_size[0] as u32,
            height: self.params.screen_size[1] as u32,
        }
    }

    /// The scroll offset applied by the shader (pixels).
    pub fn scroll_offset(&self) -> [f32; 2] {
        self.params.scroll_offset
    }

    /// Set the scroll offset applied by the vertex shader (pixels).
    pub fn set_scroll_offset(&mut self, queue: &Queue, offset: [f32; 2]) {
        if self.params.scroll_offset != offset {
            self.params.scroll_offset = offset;
            self.upload(queue);
        }
    }

    /// Toggle MSAA + stem darkening (flag bit 0).
    pub fn set_msaa_hint(&mut self, queue: &Queue, enabled: bool) {
        let new_flags = if enabled {
            self.params.flags | 1
        } else {
            self.params.flags & !1
        };
        if self.params.flags != new_flags {
            self.params.flags = new_flags;
            self.upload(queue);
        }
    }
}
