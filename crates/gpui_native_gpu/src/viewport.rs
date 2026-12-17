use crate::{
    ColorAttachment, DepthAttachment, Extent, Frame, GpuDevice, GpuError, LoadOp, RenderPass,
    RenderPassDesc, StoreOp, Texture, TextureDesc, TextureFormat, TextureRegion, TextureUsage,
    Viewport,
};
use std::{cell::RefCell, collections::HashMap};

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
    /// Where multisampled attachments live.
    pub attachments: ViewportAttachments,
}

impl Default for ViewportTargetDesc<'_> {
    fn default() -> Self {
        Self {
            label: None,
            color_format: TextureFormat::Rgba8Unorm,
            depth_format: Some(TextureFormat::Depth32Float),
            sample_count: 4,
            clear_depth: 1.,
            attachments: ViewportAttachments::Auto,
        }
    }
}

/// Where a [`ViewportTarget`] keeps its multisampled attachments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewportAttachments {
    /// [`Self::PerViewport`] where attachments take no memory
    /// ([`crate::Capabilities::transient_attachments`]), else [`Self::Shared`].
    #[default]
    Auto,
    /// Each target has multisampled color and depth of its own size and resolves straight
    /// into the shown texture.
    PerViewport,
    /// Targets drawn on one queue share multisampled color, depth and a resolve texture as
    /// large as the largest of them, and copy their area into the shown texture.
    Shared,
}

/// The textures a 3D viewport renders into, and the single-sample texture shown in the window.
///
/// Textures are allocated in steps of 256 pixels so that resizing a window rarely recreates
/// them; only the top-left [`Self::size`] pixels hold the image. A window shows one target of
/// its own, since a texture belongs to the queue that first used it. Targets made from one
/// [`GpuDevice`] share attachments under [`ViewportAttachments::Shared`].
pub struct ViewportTarget {
    device: GpuDevice,
    config: Config,
    size: Extent,
    allocated: Extent,
    textures: Textures,
    #[cfg(feature = "gpui")]
    imported: Imported,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct SharedKey {
    queue: usize,
    color_format: TextureFormat,
    depth_format: Option<TextureFormat>,
    sample_count: u32,
}

pub(crate) struct SharedAttachments {
    size: Extent,
    multisampled: Texture,
    depth: Option<Texture>,
    resolve: Texture,
}

pub(crate) type SharedCache = RefCell<HashMap<SharedKey, SharedAttachments>>;

struct Config {
    color_format: TextureFormat,
    depth_format: Option<TextureFormat>,
    sample_count: u32,
    clear_depth: f32,
    shared: bool,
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
    fn attachment(
        &self,
        device: &GpuDevice,
        size: Extent,
        format: TextureFormat,
        sample_count: u32,
    ) -> Result<Texture, GpuError> {
        device.create_texture(&TextureDesc {
            label: self.label.as_deref(),
            sample_count,
            transient: device.capabilities().transient_attachments,
            ..TextureDesc::new(size, format, TextureUsage::RENDER_TARGET)
        })
    }

    fn create(&self, device: &GpuDevice, size: Extent) -> Result<Textures, GpuError> {
        let shown = device.create_texture(&TextureDesc {
            label: self.label.as_deref(),
            ..TextureDesc::new(
                size,
                self.color_format,
                TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED,
            )
        })?;
        if self.shared {
            return Ok(Textures {
                shown,
                multisampled: None,
                depth: None,
            });
        }
        let samples = self.sample_count;
        Ok(Textures {
            shown,
            multisampled: match samples {
                1 => None,
                _ => Some(self.attachment(device, size, self.color_format, samples)?),
            },
            depth: self
                .depth_format
                .map(|format| self.attachment(device, size, format, samples))
                .transpose()?,
        })
    }

    fn create_shared(
        &self,
        device: &GpuDevice,
        size: Extent,
    ) -> Result<SharedAttachments, GpuError> {
        let samples = self.sample_count;
        Ok(SharedAttachments {
            size,
            multisampled: self.attachment(device, size, self.color_format, samples)?,
            depth: self
                .depth_format
                .map(|format| self.attachment(device, size, format, samples))
                .transpose()?,
            resolve: device.create_texture(&TextureDesc {
                label: self.label.as_deref(),
                ..TextureDesc::new(size, self.color_format, TextureUsage::RENDER_TARGET)
            })?,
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
        let shared = desc.sample_count > 1
            && match desc.attachments {
                ViewportAttachments::Auto => !device.capabilities().transient_attachments,
                ViewportAttachments::PerViewport => false,
                ViewportAttachments::Shared => true,
            };
        let config = Config {
            color_format: desc.color_format,
            depth_format: desc.depth_format,
            sample_count: desc.sample_count,
            clear_depth: desc.clear_depth,
            shared,
            label: desc.label.map(str::to_owned),
        };
        let allocated = allocation_for(device, size)?;
        Ok(Self {
            textures: config.create(device, allocated)?,
            device: device.share(),
            config,
            size,
            allocated,
            #[cfg(feature = "gpui")]
            imported: Imported::default(),
        })
    }

    /// Whether this target renders into attachments shared with other targets.
    pub fn shares_attachments(&self) -> bool {
        self.config.shared
    }

    /// Sets the image size, recreating the textures only when it leaves the allocation or
    /// shrinks to well inside it. Returns whether they were recreated.
    pub fn resize(&mut self, size: Extent) -> Result<bool, GpuError> {
        let wanted = allocation_for(&self.device, size)?;
        let outgrown = size.width > self.allocated.width || size.height > self.allocated.height;
        let shrunk = wanted.width + ALLOCATION_STEP < self.allocated.width
            || wanted.height + ALLOCATION_STEP < self.allocated.height;
        self.size = size;
        if !outgrown && !shrunk {
            return Ok(false);
        }
        self.textures = self.config.create(&self.device, wanted)?;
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

    /// The size of the shown texture, at least [`Self::size`].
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

    fn viewport(&self) -> Viewport {
        Viewport {
            x: 0.,
            y: 0.,
            width: self.size.width as f32,
            height: self.size.height as f32,
            min_depth: 0.,
            max_depth: 1.,
        }
    }

    fn depth_attachment<'a>(&self, texture: Option<&'a Texture>) -> Option<DepthAttachment<'a>> {
        texture.map(|texture| DepthAttachment {
            texture,
            load: LoadOp::Clear(self.config.clear_depth),
            store: StoreOp::Discard,
        })
    }

    /// Clears to `clear_color`, runs `draw` on a pass limited to the image area, and leaves the
    /// image in [`Self::texture`]. Pipelines must match the target's formats and sample count.
    pub fn render(
        &self,
        frame: &mut Frame<'_>,
        clear_color: [f64; 4],
        draw: impl FnOnce(&mut RenderPass<'_>) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        if self.config.shared {
            return self.render_shared(frame, clear_color, draw);
        }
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
            depth: self.depth_attachment(textures.depth.as_ref()),
        })?;
        pass.set_viewport(self.viewport());
        draw(&mut pass)
    }

    fn render_shared(
        &self,
        frame: &mut Frame<'_>,
        clear_color: [f64; 4],
        draw: impl FnOnce(&mut RenderPass<'_>) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        let key = SharedKey {
            queue: frame.queue_key(),
            color_format: self.config.color_format,
            depth_format: self.config.depth_format,
            sample_count: self.config.sample_count,
        };
        let mut cache = self.device.shared_attachments().borrow_mut();
        let needed = self.allocated;
        let current = cache.get(&key).map(|shared| shared.size);
        if current.is_none_or(|size| size.width < needed.width || size.height < needed.height) {
            let size = current.map_or(needed, |size| {
                Extent::new(size.width.max(needed.width), size.height.max(needed.height))
            });
            cache.insert(key.clone(), self.config.create_shared(&self.device, size)?);
        }
        let shared = &cache[&key];
        {
            let mut pass = frame.render_pass(&RenderPassDesc {
                color: &[ColorAttachment {
                    texture: &shared.multisampled,
                    resolve: Some(&shared.resolve),
                    load: LoadOp::Clear(clear_color),
                    store: StoreOp::Discard,
                }],
                depth: self.depth_attachment(shared.depth.as_ref()),
            })?;
            pass.set_viewport(self.viewport());
            draw(&mut pass)?;
        }
        let area = TextureRegion {
            width: self.size.width,
            height: self.size.height,
            ..Default::default()
        };
        frame.copy_texture(&shared.resolve, area, &self.textures.shown, area)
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
