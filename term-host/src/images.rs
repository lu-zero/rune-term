//! Terminal image rendering.

use term_grid::images::{
    ImageBucket, ImageInfo, ImageKey, ImagePass, ImagePlacement, ImageProtocol, ImageProvider,
};
use term_vt::{ImageProtocol as VtImageProtocol, RenderState, SurfaceId};
use rune::wgpu::{Device, Queue, RenderPass, TextureFormat};

/// Decoded terminal images by stamp.
pub struct Images {
    pass: ImagePass,
    placements: Vec<ImagePlacement>,
}

impl Images {
    /// Create the image state for a device and target format.
    pub fn new(device: &Device, format: TextureFormat) -> Self {
        Self {
            pass: ImagePass::new(device, format),
            placements: Vec::new(),
        }
    }

    /// Upload changed image placements from a render state.
    pub fn sync(
        &mut self,
        device: &Device,
        queue: &Queue,
        route: SurfaceId,
        render: &RenderState,
        cell_px: (u16, u16),
    ) {
        self.placements.clear();
        let (cw, ch) = (f32::from(cell_px.0), f32::from(cell_px.1));
        if cw <= 0.0 || ch <= 0.0 {
            self.pass.clear();
            return;
        }
        for index in 0..render.image_count() {
            let Some(placement) = render.image_placement(index, cw, ch) else {
                continue;
            };
            self.placements.push(ImagePlacement {
                image: ImageKey {
                    route: route as u64,
                    protocol: grid_protocol(placement.protocol),
                    id: placement.image_id,
                },
                z_index: placement.z_index,
                x: placement.geometry.x,
                y: placement.geometry.y,
                width: placement.geometry.width,
                height: placement.geometry.height,
                source_rect: placement.geometry.source_rect,
            });
        }
        let provider = RenderProvider { render };
        self.pass.sync(device, queue, &self.placements, &provider);
    }

    /// Drop all cached images.
    pub fn clear(&mut self) {
        self.placements.clear();
        self.pass.clear();
    }

    #[allow(clippy::too_many_arguments)]
    /// Draw one z-bucket of image quads into the pass.
    pub fn draw_bucket(
        &mut self,
        device: &Device,
        queue: &Queue,
        pass: &mut RenderPass<'_>,
        bucket: ImageBucket,
        origin: [f32; 2],
        pass_origin: [f32; 2],
        target: [u32; 2],
        srgb_blend: bool,
    ) {
        self.pass.draw(
            device,
            queue,
            pass,
            &self.placements,
            bucket,
            origin,
            pass_origin,
            target,
            srgb_blend,
        );
    }
}

struct RenderProvider<'a> {
    render: &'a RenderState,
}

impl ImageProvider for RenderProvider<'_> {
    fn image_info(&self, image: ImageKey) -> Option<ImageInfo> {
        let (width, height, stamp) = self
            .render
            .image_info(vt_protocol(image.protocol), image.id)?;
        Some(ImageInfo {
            width,
            height,
            stamp,
        })
    }

    fn image_rgba(&self, image: ImageKey, buf: &mut [u8]) -> usize {
        self.render
            .image_rgba(vt_protocol(image.protocol), image.id, buf)
    }
}

fn grid_protocol(protocol: VtImageProtocol) -> ImageProtocol {
    match protocol {
        VtImageProtocol::Kitty => ImageProtocol::Kitty,
        VtImageProtocol::Inline => ImageProtocol::Inline,
    }
}

fn vt_protocol(protocol: ImageProtocol) -> VtImageProtocol {
    match protocol {
        ImageProtocol::Kitty => VtImageProtocol::Kitty,
        ImageProtocol::Inline => VtImageProtocol::Inline,
    }
}
