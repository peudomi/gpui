use crate::{
    ColorAttachment, DepthAttachment, Extent, Frame, GpuDevice, GpuError, LoadOp, RenderPass,
    RenderPassDesc, StoreOp, Texture, TextureDesc, TextureFormat, TextureUsage, Viewport,
};

const ALLOCATION_STEP: u32 = 256;

/// How a [`ViewportTarget`] renders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportTargetDesc<'a> {
    /// A name for debuggers.
    pub label: Option<&'a str>,
    /// Format of the texture shown.
    pub color_format: TextureFormat,
    /// Depth testing, if any.
    pub depth_format: Option<TextureFormat>,
    /// Samples per pixel: 1, or 4 to render multisampled and resolve.
    pub sample_count: u32,
    /// Depth value a pass starts with.
    pub clear_depth: f32,
}

impl Default for ViewportTargetDesc<'_> {
    fn default() -> Self {
        Self {
            label: None,
            color_format: TextureFormat::Rgba8Unorm,
            depth_format: Some(TextureFormat::Depth32Float),
            sample_count: 4,
            clear_depth: 1.,
        }
    }
}

/// The textures a 3D viewport renders into: a multisampled color and depth attachment that use
/// no memory where the device allows, and the single-sample texture shown in the window.
///
/// Textures are allocated in steps of 256 pixels so that resizing a window rarely recreates
/// them; only the top-left [`Self::size`] pixels hold the image. A window shows one target of
/// its own, since a texture belongs to the queue that first used it.
pub struct ViewportTarget {
    config: Config,
    size: Extent,
    allocated: Extent,
    textures: Textures,
    #[cfg(feature = "gpui")]
    imported: Imported,
}

struct Config {
    color_format: TextureFormat,
    depth_format: Option<TextureFormat>,
    sample_count: u32,
    clear_depth: f32,
    label: Option<String>,
}

struct Textures {
    shown: Texture,
    multisampled: Option<Texture>,
    depth: Option<Texture>,
}

#[cfg(feature = "gpui")]
#[derive(Default)]
struct Imported {
    current: Option<gpui::TextureId>,
    replaced: Vec<gpui::TextureId>,
}

fn allocation_for(device: &GpuDevice, size: Extent) -> Result<Extent, GpuError> {
    let max = device.limits().max_texture_dimension_2d;
    if size.width == 0 || size.height == 0 || size.width > max || size.height > max {
        return Err(GpuError::InvalidArgument(format!(
            "viewport size {size:?} is outside 1..={max}"
        )));
    }
    let round = |extent: u32| extent.next_multiple_of(ALLOCATION_STEP).min(max);
    Ok(Extent::new(round(size.width), round(size.height)))
}

impl Config {
    fn create(&self, device: &GpuDevice, size: Extent) -> Result<Textures, GpuError> {
        let label = self.label.as_deref();
        let transient = device.capabilities().transient_attachments;
        let attachment = |format| {
            device.create_texture(&TextureDesc {
                label,
                sample_count: self.sample_count,
                transient,
                ..TextureDesc::new(size, format, TextureUsage::RENDER_TARGET)
            })
        };
        Ok(Textures {
            shown: device.create_texture(&TextureDesc {
                label,
                ..TextureDesc::new(
                    size,
                    self.color_format,
                    TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED,
                )
            })?,
            multisampled: match self.sample_count {
                1 => None,
                _ => Some(attachment(self.color_format)?),
            },
            depth: self.depth_format.map(attachment).transpose()?,
        })
    }
}

impl ViewportTarget {
    /// Creates the textures for an image of `size` pixels.
    pub fn new(
        device: &GpuDevice,
        desc: &ViewportTargetDesc<'_>,
        size: Extent,
    ) -> Result<Self, GpuError> {
        if desc.color_format.is_depth() || desc.depth_format.is_some_and(|depth| !depth.is_depth())
        {
            return Err(GpuError::InvalidArgument(
                "a viewport needs a color format and a depth format".into(),
            ));
        }
        let config = Config {
            color_format: desc.color_format,
            depth_format: desc.depth_format,
            sample_count: desc.sample_count,
            clear_depth: desc.clear_depth,
            label: desc.label.map(str::to_owned),
        };
        let allocated = allocation_for(device, size)?;
        Ok(Self {
            textures: config.create(device, allocated)?,
            config,
            size,
            allocated,
            #[cfg(feature = "gpui")]
            imported: Imported::default(),
        })
    }

    /// Sets the image size, recreating the textures only when it leaves the allocation or
    /// shrinks to well inside it. Returns whether they were recreated.
    pub fn resize(&mut self, device: &GpuDevice, size: Extent) -> Result<bool, GpuError> {
        let wanted = allocation_for(device, size)?;
        let outgrown = size.width > self.allocated.width || size.height > self.allocated.height;
        let shrunk = wanted.width + ALLOCATION_STEP < self.allocated.width
            || wanted.height + ALLOCATION_STEP < self.allocated.height;
        self.size = size;
        if !outgrown && !shrunk {
            return Ok(false);
        }
        self.textures = self.config.create(device, wanted)?;
        self.allocated = wanted;
        #[cfg(feature = "gpui")]
        if let Some(previous) = self.imported.current.take() {
            self.imported.replaced.push(previous);
        }
        Ok(true)
    }

    /// The image size in pixels.
    pub fn size(&self) -> Extent {
        self.size
    }

    /// The size of the textures, at least [`Self::size`].
    pub fn allocated_size(&self) -> Extent {
        self.allocated
    }

    /// The fraction of [`Self::texture`] the image covers, for sampling it with normalized
    /// coordinates.
    pub fn uv_scale(&self) -> [f32; 2] {
        [
            self.size.width as f32 / self.allocated.width as f32,
            self.size.height as f32 / self.allocated.height as f32,
        ]
    }

    /// The single-sample texture holding the image.
    pub fn texture(&self) -> &Texture {
        &self.textures.shown
    }

    /// Starts a pass that clears to `clear_color` and draws into the image area, resolving
    /// multisampled color into [`Self::texture`].
    pub fn render_pass<'f>(
        &self,
        frame: &'f mut Frame<'_>,
        clear_color: [f64; 4],
    ) -> Result<RenderPass<'f>, GpuError> {
        let textures = &self.textures;
        let color = match &textures.multisampled {
            Some(multisampled) => ColorAttachment {
                texture: multisampled,
                resolve: Some(&textures.shown),
                load: LoadOp::Clear(clear_color),
                store: StoreOp::Discard,
            },
            None => ColorAttachment {
                texture: &textures.shown,
                resolve: None,
                load: LoadOp::Clear(clear_color),
                store: StoreOp::Store,
            },
        };
        let mut pass = frame.render_pass(&RenderPassDesc {
            color: &[color],
            depth: textures.depth.as_ref().map(|texture| DepthAttachment {
                texture,
                load: LoadOp::Clear(self.config.clear_depth),
                store: StoreOp::Discard,
            }),
        })?;
        pass.set_viewport(Viewport {
            x: 0.,
            y: 0.,
            width: self.size.width as f32,
            height: self.size.height as f32,
            min_depth: 0.,
            max_depth: 1.,
        });
        Ok(pass)
    }

    /// The [`Self::texture`] registered with `window`. Registers it again after
    /// [`Self::resize`] recreated it and releases the previous registration.
    #[cfg(feature = "gpui")]
    pub fn texture_id(&mut self, window: &gpui::Window) -> Result<gpui::TextureId, GpuError> {
        for previous in self.imported.replaced.drain(..) {
            window.drop_texture(previous);
        }
        if let Some(id) = self.imported.current {
            return Ok(id);
        }
        let id = self.textures.shown.import(window)?;
        self.imported.current = Some(id);
        Ok(id)
    }

    /// Releases the window's registrations of this target's textures.
    #[cfg(feature = "gpui")]
    pub fn release(mut self, window: &gpui::Window) {
        let imported = std::mem::take(&mut self.imported);
        for id in imported.replaced.into_iter().chain(imported.current) {
            window.drop_texture(id);
        }
    }
}
