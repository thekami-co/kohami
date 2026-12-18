use std::{
    borrow::Cow,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyElement, App, Asset, Bounds, DevicePixels, ImageCacheError, IntoElement, Pixels, Point,
    RenderImage, Size, Styled, SvgSize, Window, canvas, ease_in_out, img, point, px, size,
};

#[derive(Clone, Copy, Hash)]
pub(crate) enum Pleat {
    Curious,
    Focused,
    Puzzled,
    Relieved,
    Singing,
}

impl Pleat {
    fn svg(self) -> &'static str {
        match self {
            Self::Curious => include_str!("../assets/brand/pleat-curious.svg"),
            Self::Focused => include_str!("../assets/brand/pleat-focused.svg"),
            Self::Puzzled => include_str!("../assets/brand/pleat-puzzled.svg"),
            Self::Relieved => include_str!("../assets/brand/pleat-relieved.svg"),
            Self::Singing => include_str!("../assets/brand/pleat-singing.svg"),
        }
    }
}

#[derive(Clone, Copy, Hash)]
enum PleatLayer {
    Whole,
    Body,
    Eyes,
}

// Layer bounds in the portrait's 256 × 256 coordinate space.
const EYES: Crop = Crop {
    x: 80.,
    y: 116.,
    width: 98.,
    height: 50.,
};
const BLINK: Duration = Duration::from_millis(340);

#[derive(Clone, Copy)]
struct Crop {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Crop {
    fn svg(self, contents: &str) -> String {
        let Self {
            x,
            y,
            width,
            height,
        } = self;
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {width} {height}" width="{width}" height="{height}">{contents}</svg>"#
        )
    }

    fn bounds(self, origin: Point<Pixels>, scale: f32, stretch: f32, rise: f32) -> Bounds<Pixels> {
        Bounds::new(
            origin
                + point(
                    px(self.x * scale),
                    px((self.y + self.height * (1. - stretch) / 2. - rise) * scale),
                ),
            size(px(self.width * scale), px(self.height * stretch * scale)),
        )
    }
}

fn split_layer<'a>(svg: &'a str, start: &str, end: &str) -> (&'a str, &'a str, &'a str) {
    let (before, tagged) = svg.split_once(start).expect("embedded Pleat layer starts");
    let (layer, after) = tagged.split_once(end).expect("embedded Pleat layer ends");
    (before, layer, after)
}

#[derive(Clone, Copy, Hash)]
enum Artwork {
    WelcomeLight,
    WelcomeDark,
    Flight,
    Pleat(Pleat, PleatLayer),
    Icon,
}

impl Artwork {
    fn svg(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::WelcomeLight => include_str!("../assets/brand/kohami-pleat-welcome.svg"),
            Self::WelcomeDark => include_str!("../assets/brand/kohami-pleat-welcome-dark.svg"),
            Self::Flight => include_str!("../assets/brand/pleat-flight.svg"),
            Self::Icon => include_str!("../assets/brand/kohami-app-icon.svg"),
            Self::Pleat(pleat, PleatLayer::Whole) => pleat.svg(),
            Self::Pleat(pleat, layer) => {
                let (before, eyes, after) =
                    split_layer(pleat.svg(), "<!-- eyes -->", "<!-- /eyes -->");
                return Cow::Owned(match layer {
                    PleatLayer::Body => [before, after].concat(),
                    PleatLayer::Eyes => EYES.svg(eyes),
                    PleatLayer::Whole => unreachable!(),
                });
            }
        })
    }

    fn load(
        self,
        width: f32,
        height: f32,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let scale = window.scale_factor();
        let pixels = size(
            DevicePixels((width * scale).round() as i32),
            DevicePixels((height * scale).round() as i32),
        );
        window.use_asset::<BrandImage>(&(self, pixels), cx)
    }

    fn image(self, width: f32, height: f32) -> impl IntoElement {
        img(move |window: &mut Window, cx: &mut App| self.load(width, height, window, cx))
            .w(px(width))
            .h(px(height))
            .flex_none()
    }
}

struct BrandImage;

impl Asset for BrandImage {
    type Source = (Artwork, Size<DevicePixels>);
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        (artwork, pixels): Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        async move {
            // Rasterize at the cached device size instead of shrinking a full-size SVG bitmap.
            let svg = renderer.parse_svg(artwork.svg().as_bytes())?;
            Ok(renderer.render_parsed(&svg, SvgSize::ExactSize(pixels))?)
        }
    }
}

pub(crate) fn paper_planes(mascot_size: f32) -> impl IntoElement {
    // The illustration leaves a 120-unit square in the center for any Pleat pose.
    let scale = mascot_size / 120.;
    Artwork::Flight.image(390. * scale, 144. * scale)
}

pub(crate) fn welcome(page_id: i64, dark: bool, size: f32) -> impl IntoElement {
    let artwork = match page_id.rem_euclid(5) {
        2 => Artwork::Pleat(Pleat::Focused, PleatLayer::Whole),
        3 => Artwork::Pleat(Pleat::Puzzled, PleatLayer::Whole),
        4 => Artwork::Pleat(Pleat::Relieved, PleatLayer::Whole),
        _ if dark => Artwork::WelcomeDark,
        _ => Artwork::WelcomeLight,
    };
    artwork.image(size, size)
}

pub(crate) fn portrait(pleat: Pleat, edge: f32, motion_at: Option<Instant>) -> AnyElement {
    if matches!(pleat, Pleat::Singing) {
        return Artwork::Pleat(pleat, PleatLayer::Whole)
            .image(edge, edge)
            .into_any_element();
    }
    let scale = edge / 256.;
    canvas(
        move |_, window, cx| {
            let body = Artwork::Pleat(pleat, PleatLayer::Body).load(edge, edge, window, cx);
            let eyes = Artwork::Pleat(pleat, PleatLayer::Eyes).load(
                EYES.width * scale,
                EYES.height * scale,
                window,
                cx,
            );
            body.and_then(Result::ok).zip(eyes.and_then(Result::ok))
        },
        move |bounds, layers, window, _| {
            let Some((body, eyes)) = layers else { return };
            let open =
                if let Some(elapsed) = motion_at.map(|at| at.elapsed()).filter(|t| *t < BLINK) {
                    window.request_animation_frame();
                    eye_openness(elapsed)
                } else {
                    1.
                };
            let eye_bounds = EYES.bounds(bounds.origin, scale, open, 0.);
            let _ = window.paint_image(bounds, bounds, Default::default(), body, 0, false);
            let _ = window.paint_image(eye_bounds, eye_bounds, Default::default(), eyes, 0, false);
        },
    )
    .size(px(edge))
    .flex_none()
    .into_any_element()
}

fn eye_openness(elapsed: Duration) -> f32 {
    let ms = elapsed.as_secs_f32() * 1_000.;
    let closed = if ms < 120. {
        ease_in_out(ms / 120.)
    } else if ms < 168. {
        1.
    } else {
        1. - ease_in_out(((ms - 168.) / 172.).min(1.))
    };
    1. - 0.88 * closed
}

pub(crate) fn icon(size: f32) -> impl IntoElement {
    Artwork::Icon.image(size, size)
}
