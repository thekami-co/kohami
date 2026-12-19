use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures::executor::block_on;
use serde::Serialize;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SIZE: wgpu::Extent3d = wgpu::Extent3d {
    width: 1280,
    height: 720,
    depth_or_array_layers: 1,
};

// One oversized triangle covers the entire target without a vertex buffer.
const SHADER: &str = r#"
@vertex
fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let corners = array(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    return vec4f(corners[i], 0.0, 1.0);
}

@fragment
fn fragment(@builtin(position) p: vec4f) -> @location(0) vec4f {
    let rings = fract(length(p.xy) / 64.0);
    return vec4f(fract(p.xy / 256.0), rings, 1.0);
}
"#;

#[derive(Serialize)]
pub(super) struct Info {
    model: String,
    vendor: &'static str,
    vendor_id: u32,
    device_id: u32,
    device_type: &'static str,
    backend: &'static str,
    driver_name: Option<String>,
    driver_version: Option<String>,
    width: u32,
    height: u32,
}

pub(super) struct Probe {
    device: wgpu::Device,
    device_type: &'static str,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    target: wgpu::TextureView,
    failure: Arc<OnceLock<&'static str>>,
}

impl Probe {
    pub(super) fn new() -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .context("No Vulkan or DirectX 12 graphics adapter available")?;
        let device_type = match adapter.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => "discrete",
            wgpu::DeviceType::IntegratedGpu => "integrated",
            _ => bail!("The graphics benchmark requires a physical GPU"),
        };
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits::downlevel_defaults(),
            ..Default::default()
        }))
        .context("Could not open the graphics device")?;

        // Replace wgpu's default panic handler. Never count a failed draw as a fast frame.
        let failure = Arc::new(OnceLock::new());
        let errors = Arc::clone(&failure);
        device.on_uncaptured_error(Arc::new(move |error| {
            errors.get_or_init(|| match error {
                wgpu::Error::OutOfMemory { .. } => "Graphics device out of memory",
                wgpu::Error::Validation { .. } => "Graphics workload failed validation",
                wgpu::Error::Internal { .. } => "Internal graphics device error",
            });
        }));
        let lost = Arc::clone(&failure);
        device.set_device_lost_callback(move |_, _| {
            lost.get_or_init(|| "Graphics device lost");
        });

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: SIZE,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: None,
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: None,
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let mut probe = Self {
            device,
            device_type,
            queue,
            pipeline,
            target: target.create_view(&Default::default()),
            failure,
        };
        // Keep first-use driver compilation and allocation out of the samples.
        probe.frame()?;
        Ok(probe)
    }

    pub(super) fn info(&self) -> Info {
        let adapter = self.device.adapter_info();
        // wgpu 31 puts the DXGI version in `driver`. Vulkan exposes a driver
        // name and a free-form version string; preserve the latter verbatim.
        let (name, version) = if adapter.backend == wgpu::Backend::Dx12 {
            (String::new(), adapter.driver)
        } else {
            (adapter.driver, adapter.driver_info)
        };
        Info {
            model: adapter.name,
            vendor: match adapter.vendor {
                0x1002 => "AMD",
                0x10de => "NVIDIA",
                0x8086 => "Intel",
                _ => "other",
            },
            vendor_id: adapter.vendor,
            device_id: adapter.device,
            device_type: self.device_type,
            backend: adapter.backend.to_str(),
            driver_name: (!matches!(name.as_str(), "" | "?")).then_some(name),
            driver_version: (!matches!(version.as_str(), "" | "?" | "0.0.0.0")).then_some(version),
            width: SIZE.width,
            height: SIZE.height,
        }
    }

    /// Wall time from command encoding through GPU completion, without presentation.
    pub(super) fn frame(&mut self) -> Result<Duration> {
        let start = Instant::now();
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.draw(0..3, 0..1);
        }
        let submission = self.queue.submit([encoder.finish()]);
        if let Some(&error) = self.failure.get() {
            bail!(error);
        }
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission.context("Graphics submission failed")?),
            timeout: Some(Duration::from_secs(2)),
        })?;
        let elapsed = start.elapsed();
        if let Some(&error) = self.failure.get() {
            bail!(error);
        }
        Ok(elapsed)
    }
}
