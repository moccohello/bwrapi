//! The hook table's renderer entry puts a copy of the renderer's vtable on the renderer. Its `render` draws the lists of
//! all sessions into one texture the size of the game screen, as BWAPI draws into the game's screen buffer, and adds it
//! to the game's draw queue in the game's own vertex and command layout. Above it go the shapes the renderer draws, the
//! text in the sessions' fonts among them, composed into one layer on the game's D3D11 device when there is one and
//! quads of an image atlas and of glyph pages otherwise, and above those the text in the game's TrueType font.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bwrapi_protocol::draw::target;
pub use bwrapi_protocol::draw::{coordinates, filter_kind, image_flag, shape_kind, DrawShape, FILTER_PARAMS, HIDDEN_HUD, HIDDEN_WORLD, TEXT_COLORS};

use crate::anchor::{self, Depth};

mod motion;
mod sheets;
use motion::{Live, Motion, Pose};
use sheets::{Item, Overflow, Reference, SheetPart, Sheets, Work};

use crate::bitmap::{self, text_code, Canvas, Font, Rect, Renderer, WideGlyph, COLOR_ROWS, INVISIBLE_PIXELS};
use crate::font::{self, Flow, FontSpec, GlyphBitmap, GlyphKey, Grown, Shelves, TextLayout};
use crate::gpu::{self, Dash, Look, Paint, Prim, Shadow, TextPrim};
use crate::lock;

pub(crate) type Palette = [u32; 256];
pub(crate) type FontColors = [[u8; 8]; 24];

#[derive(Clone, Copy)]
pub(crate) struct GameColors<'a> {
    pub(crate) palette: &'a Palette,
    pub(crate) font: &'a FontColors,
}

/// `sharp` lists are drawn by the game's renderer at the window's resolution; the others into the canvas, but for
/// their sprites.
pub(crate) struct DrawList {
    owner: usize,
    shapes: Vec<DrawShape>,
    text: Arc<Vec<u8>>,
    pixels: Arc<Vec<u8>>,
    /// A number of `pixels`, the same for every list that has them.
    pixels_id: u64,
    pub(crate) palette: bool,
    sharp: bool,
    pub(crate) text_colors: [u32; TEXT_COLORS],
    /// What each shape is drawn with beyond its record while the list shows its shapes on their way; empty when every
    /// shape shows as its record says.
    live: Vec<Live>,
    /// The same for every list in which the shapes that are not `moving` are the same, in the same order.
    serial: u64,
}

impl DrawList {
    pub(crate) fn new(owner: usize) -> Self {
        Self {
            owner,
            shapes: Vec::new(),
            text: Arc::default(),
            pixels: Arc::default(),
            pixels_id: 0,
            palette: false,
            sharp: false,
            text_colors: [0; TEXT_COLORS],
            live: Vec::new(),
            serial: next_serial(),
        }
    }

    fn live(&self, index: usize) -> Live {
        self.live.get(index).copied().unwrap_or_else(|| Live::of(&self.shapes[index]))
    }

    /// The shapes as the canvas draws them, in whole pixels: a moving one moved, sized and faded as it shows.
    fn canvas_shapes(&self) -> std::borrow::Cow<'_, [DrawShape]> {
        if !self.live.iter().any(|live| live.moving) {
            return std::borrow::Cow::Borrowed(&self.shapes);
        }
        let shapes = self.shapes.iter().zip(&self.live).map(|(shape, live)| match live.moving && !self.quad(shape) {
            true => baked(shape, &live.look, self.palette),
            false => *shape,
        });
        std::borrow::Cow::Owned(shapes.collect())
    }

    /// Whether the renderer, not the canvas, draws `shape`; the clip and the opacity act on what the renderer draws.
    fn quad(&self, shape: &DrawShape) -> bool {
        self.sharp || matches!(shape.kind, shape_kind::SPRITE | shape_kind::CLIP | shape_kind::OPACITY) || in_font(shape) || placed(shape)
    }

    fn text_of(&self, shape: &DrawShape) -> Option<&[u8]> {
        self.text.get(shape.data_offset as usize..(shape.data_offset as usize).checked_add(shape.data_len as usize)?)
    }

    /// The blocks of the list's pixels its window-resolution image shapes draw, each once.
    fn inline_keys(&self) -> Vec<ImageKey> {
        let mut keys = Vec::new();
        for shape in self.shapes.iter().filter(|shape| self.sharp && shape.kind == shape_kind::IMAGE) {
            let key = ImageKey::inline(shape, self.pixels_id);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }

    /// The image of the block `key` of [`DrawList::inline_keys`], which shares the list's pixels.
    fn inline_image(&self, key: ImageKey) -> Option<Image> {
        let ImageKey::Inline { offset, width, height, .. } = key else { return None };
        Some(Image {
            width: width as usize,
            height: height as usize,
            bytes: Arc::clone(&self.pixels) as Bytes,
            offset: offset as usize,
            look: Look::default(),
        })
    }
}

/// `shape` with its pose put into its whole-pixel columns: its points moved, its size around its middle and its alpha.
fn baked(shape: &DrawShape, pose: &Pose, palette: bool) -> DrawShape {
    let round = |value: f64| value.round() as i32;
    let [dx, dy] = pose.offset;
    let (points, radii) = match shape.kind {
        shape_kind::TRIANGLE => (3, false),
        shape_kind::CIRCLE | shape_kind::ELLIPSE => (1, true),
        shape_kind::TEXT | shape_kind::DOT => (1, false),
        _ => (2, false),
    };
    let mut xs = [shape.x1, shape.x2, shape.extra1].map(f64::from);
    let mut ys = [shape.y1, shape.y2, shape.extra2].map(f64::from);
    if pose.scale != 1.0 && points > 1 {
        let middle = (xs[..points].iter().sum::<f64>() / points as f64, ys[..points].iter().sum::<f64>() / points as f64);
        for at in 0..points {
            xs[at] = middle.0 + (xs[at] - middle.0) * pose.scale;
            ys[at] = middle.1 + (ys[at] - middle.1) * pose.scale;
        }
    }
    let mut out = DrawShape { x1: round(xs[0] + dx), y1: round(ys[0] + dy), ..*shape };
    if points > 1 {
        (out.x2, out.y2) = (round(xs[1] + dx), round(ys[1] + dy));
    }
    if points > 2 {
        (out.extra1, out.extra2) = (round(xs[2] + dx), round(ys[2] + dy));
    }
    if radii {
        (out.extra1, out.extra2) = (round(f64::from(shape.extra1) * pose.scale), round(f64::from(shape.extra2) * pose.scale));
    }
    out.color = pose.ink.unwrap_or(shape.color);
    if !palette && pose.alpha < 1.0 {
        let alpha = (f64::from(out.color >> 24) * pose.alpha).round() as u32;
        out.color = out.color & 0x00ff_ffff | alpha << 24;
    }
    out
}

/// A text shape in a font of its session's, which the renderer draws in the list's order.
fn in_font(shape: &DrawShape) -> bool {
    shape.kind == shape_kind::TEXT && shape.font != 0
}

/// A shape placed on a target or in a layer of its own, which the renderer draws whatever its list's resolution.
pub(crate) fn placed(shape: &DrawShape) -> bool {
    shape.target != target::NONE || shape.layer != 0
}

/// One list per session, in the order the sessions first drew. A render takes the lists as `Arc`s, so it draws without the lock.
static LISTS: Mutex<Vec<(usize, Arc<DrawList>)>> = Mutex::new(Vec::new());
/// The owners and the numbers of the pixels the render shows: of the lists it took and of their shapes going away.
/// Their image blocks stay while it does; taken after `LISTS`.
static SHOWN_PIXELS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
static SHAPES: AtomicUsize = AtomicUsize::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static SERIAL: AtomicU64 = AtomicU64::new(0);

fn next_serial() -> u64 {
    SERIAL.fetch_add(1, Ordering::Relaxed) + 1
}
static PLACED: AtomicU8 = AtomicU8::new(0);
/// The size the game last rendered at, width in the high half; 0 until its first screen update.
static RENDER_SIZE: AtomicU64 = AtomicU64::new(0);
/// 1 while the game's draw commands are HD, 0 while SD, 255 until one was seen.
static RENDER_HD: AtomicU8 = AtomicU8::new(u8::MAX);

pub(crate) fn render_input() -> Option<bwrapi_engine::RenderInput> {
    let size = RENDER_SIZE.load(Ordering::Relaxed);
    (size != 0).then(|| bwrapi_engine::RenderInput { width: (size >> 32) as i32, height: size as u32 as i32, hd: RENDER_HD.load(Ordering::Relaxed) })
}

/// An image a session set by number, or a block of a window-resolution list's pixels, by the number of the pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ImageKey {
    Set(u32),
    Inline { pixels: u64, offset: u32, width: i32, height: i32 },
}

impl ImageKey {
    fn inline(shape: &DrawShape, pixels: u64) -> Self {
        Self::Inline { pixels, offset: shape.data_offset, width: shape.extra1, height: shape.extra2 }
    }
}

/// Bytes that stay as they are while an image holds them: a copy, a list's pixels, or a mapping another process filled.
pub(crate) type Bytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// RGBA bytes, top row first, drawn as `look` says: `width * height * 4` bytes of `bytes` from `offset`, which a list's
/// image blocks share with the list.
pub(crate) struct Image {
    width: usize,
    height: usize,
    bytes: Bytes,
    offset: usize,
    look: Look,
}

impl Image {
    fn pixels(&self) -> &[u8] {
        &(*self.bytes).as_ref()[self.offset..][..self.width * self.height * 4]
    }
}

fn look(flags: u32) -> Look {
    Look { premultiplied: flags & image_flag::PREMULTIPLIED != 0, nearest: flags & image_flag::NEAREST != 0 }
}

/// An empty buffer that holds `bytes` without growing, or `OutOfMemory` when the memory cannot hold them.
fn buffer(bytes: usize) -> Result<Vec<u8>, DrawError> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(bytes).map_err(|_| DrawError::OutOfMemory)?;
    Ok(buffer)
}

fn copied(bytes: &[u8]) -> Result<Vec<u8>, DrawError> {
    let mut copy = buffer(bytes.len())?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

struct ImagePixels(Arc<Image>);

impl AsRef<[u8]> for ImagePixels {
    fn as_ref(&self) -> &[u8] {
        self.0.pixels()
    }
}

/// A list the renderer draws shapes of, or an image of a session, needs the game's device: it is taken from the
/// render after the first.
static DEVICE_WANTED: AtomicBool = AtomicBool::new(false);

/// The images of every session, with a count of their changes the atlas and the device follow, and the images that
/// are textures other processes share, which only the device holds.
#[derive(Default)]
pub(crate) struct Images {
    version: u64,
    entries: Vec<((usize, ImageKey), Arc<Image>)>,
    shared: Vec<(usize, ImageKey)>,
}

impl Images {
    const fn new() -> Self {
        Self { version: 0, entries: Vec::new(), shared: Vec::new() }
    }

    fn replace(&mut self, drop: impl Fn(&(usize, ImageKey)) -> bool, images: impl IntoIterator<Item = ((usize, ImageKey), Arc<Image>)>) {
        self.entries.retain(|(key, _)| !drop(key));
        self.entries.extend(images);
        self.version += 1;
    }
}

static IMAGES: Mutex<Images> = Mutex::new(Images::new());

/// Sets the owner's image `image` to `width` by `height` RGBA `pixels` drawn as the `image_flag` bits `flags` say; `None`
/// drops it. Fails, keeping the image it would replace, when the memory cannot hold a copy of the pixels.
pub(crate) fn set_image(owner: usize, image: u32, width: usize, height: usize, pixels: Option<&[u8]>, flags: u32) -> Result<(), DrawError> {
    let bytes: Option<Bytes> = match pixels {
        Some(pixels) => Some(Arc::new(copied(pixels)?)),
        None => None,
    };
    set_image_bytes(owner, image, width, height, bytes, flags);
    Ok(())
}

/// [`set_image`] with bytes that are not copied: `width * height * 4` of them.
pub(crate) fn set_image_bytes(owner: usize, image: u32, width: usize, height: usize, bytes: Option<Bytes>, flags: u32) {
    crate::pictures::forget(owner, Some(image));
    put_image_bytes(owner, image, width, height, bytes, flags);
}

fn put_image_bytes(owner: usize, image: u32, width: usize, height: usize, bytes: Option<Bytes>, flags: u32) {
    let key = (owner, ImageKey::Set(image));
    let image = bytes.map(|bytes| {
        DEVICE_WANTED.store(true, Ordering::Release);
        (key, Arc::new(Image { width, height, bytes, offset: 0, look: look(flags) }))
    });
    let mut images = lock(&IMAGES);
    if let Some(at) = images.shared.iter().position(|known| *known == key) {
        images.shared.swap_remove(at);
        if image.is_none() {
            gpu::remove_image(key);
        }
    }
    images.replace(|known| *known == key, image);
}

/// Sets the owner's image `image` to the game's own picture `id` of the `game_image` kind `kind`, read from the game's
/// data in the resolution the game draws in, drawn as the `image_flag` bits `flags` say. The pictures thread reads it;
/// [`image_state`] tells when it shows.
pub(crate) fn set_game_image(owner: usize, image: u32, kind: u32, id: u32, flags: u32) -> Result<(), DrawError> {
    crate::pictures::want(owner, image, kind, id, flags);
    Ok(())
}

/// Whether the game pictures are read in HD: unless the game is known to draw SD.
pub(crate) fn game_images_hd() -> bool {
    RENDER_HD.load(Ordering::Relaxed) != 0
}

/// Shows a game picture the pictures thread read as the owner's image.
pub(crate) fn show_game_image(owner: usize, image: u32, picture: crate::pictures::Picture, flags: u32) {
    put_image_bytes(owner, image, picture.width, picture.height, Some(Arc::new(picture.rgba)), flags);
}

/// How the owner's image `image` stands, as an `image_state` value. Without the device an image is drawn from the atlas
/// at once.
pub(crate) fn image_state(owner: usize, image: u32) -> u32 {
    use bwrapi_protocol::draw::image_state::{FAILED, NONE, PENDING, READY};
    if let Some(state) = crate::pictures::state(owner, image) {
        return state;
    }
    let key = (owner, ImageKey::Set(image));
    {
        let images = lock(&IMAGES);
        if !images.shared.contains(&key) && !images.entries.iter().any(|(known, _)| *known == key) {
            return NONE;
        }
    }
    match gpu::state() {
        gpu::State::Ready(_) => match gpu::image(key) {
            Some((true, true)) => READY,
            Some((true, false)) => FAILED,
            _ => PENDING,
        },
        gpu::State::Pending | gpu::State::Unusable => READY,
    }
}

pub fn remove_images(owner: usize) {
    crate::pictures::forget(owner, None);
    let mut images = lock(&IMAGES);
    if images.shared.iter().any(|(known, _)| *known == owner) {
        images.shared.retain(|(known, _)| *known != owner);
        gpu::remove_owner(owner);
    }
    if images.entries.iter().any(|((known, _), _)| *known == owner) {
        images.replace(|(known, _)| *known == owner, []);
    }
}

/// Makes the texture another process shares by `handle` the owner's image `image`, in place of the pixels set for it,
/// drawn as the `image_flag` bits `flags` say.
pub(crate) fn share_image(owner: usize, image: u32, handle: isize, flags: u32) -> Result<(), DrawError> {
    crate::pictures::forget(owner, Some(image));
    let key = (owner, ImageKey::Set(image));
    DEVICE_WANTED.store(true, Ordering::Release);
    let mut images = lock(&IMAGES);
    match gpu::state() {
        gpu::State::Ready(_) => {}
        gpu::State::Pending => return Err(DrawError::NoDevice),
        gpu::State::Unusable => return Err(DrawError::NoComposer),
    }
    if !gpu::open_shared(key, handle, look(flags)) {
        return Err(DrawError::SharedTexture);
    }
    images.replace(|known| *known == key, []);
    if !images.shared.contains(&key) {
        images.shared.push(key);
    }
    Ok(())
}

/// Where the images go while there is a device.
trait ImageSink {
    fn set(&mut self, key: (usize, ImageKey), image: &Arc<Image>);
    fn remove(&mut self, key: (usize, ImageKey));
}

struct Device;

impl ImageSink for Device {
    fn set(&mut self, key: (usize, ImageKey), image: &Arc<Image>) {
        gpu::set_image(key, image.width as u32, image.height as u32, ImagePixels(Arc::clone(image)), image.look);
    }

    fn remove(&mut self, key: (usize, ImageKey)) {
        gpu::remove_image(key);
    }
}

/// The images the device of `generation` was given, as of `version` of [`IMAGES`].
#[derive(Default)]
struct Sent {
    generation: Option<u64>,
    version: Option<u64>,
    entries: Vec<((usize, ImageKey), Arc<Image>)>,
}

impl Sent {
    /// Gives the device what changed since; a new device gets every image.
    fn follow(&mut self, generation: u64, images: &Images, sink: &mut impl ImageSink) {
        if self.generation != Some(generation) {
            *self = Self { generation: Some(generation), ..Self::default() };
        }
        if self.version == Some(images.version) {
            return;
        }
        self.version = Some(images.version);
        let has = |entries: &[((usize, ImageKey), Arc<Image>)], key: &(usize, ImageKey)| entries.iter().any(|(known, _)| known == key);
        for (key, _) in &self.entries {
            if !has(&images.entries, key) && !images.shared.contains(key) {
                sink.remove(*key);
            }
        }
        for (key, image) in &images.entries {
            if !self.entries.iter().any(|(known, sent)| known == key && Arc::ptr_eq(sent, image)) {
                sink.set(*key, image);
            }
        }
        self.entries.clone_from(&images.entries);
    }
}

mod placed {
    pub const MAP: u8 = 1;
    pub const MOUSE: u8 = 2;
}

/// What each session set, the last set on top; a session's entry is dropped when it clears or closes.
struct Owned<T>(Mutex<Vec<(usize, T)>>);

impl<T> Owned<T> {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// Replaces the owner's entry (`None` drops it) and runs `publish` on the table under the lock, so the last writer publishes last.
    fn set(&self, owner: usize, value: Option<T>, publish: impl FnOnce(&[(usize, T)])) {
        let mut entries = lock(&self.0);
        entries.retain(|(key, _)| *key != owner);
        entries.extend(value.map(|value| (owner, value)));
        publish(&entries);
    }

    fn top(&self) -> Option<T>
    where
        T: Copy,
    {
        lock(&self.0).last().map(|(_, value)| *value)
    }
}

/// The parts hidden for each session that asked, and their union the render reads.
static HIDE: Owned<u32> = Owned::new();
static HIDDEN: AtomicU32 = AtomicU32::new(0);

pub fn hide_ui(owner: usize, parts: u32) {
    HIDE.set(owner, (parts != 0).then_some(parts), |hide| {
        HIDDEN.store(hide.iter().fold(0, |union, (_, parts)| union | parts), Ordering::Release);
    });
}

pub fn unhide_ui(owner: usize) {
    hide_ui(owner, 0);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Filter {
    pub(crate) kind: u32,
    pub(crate) strength: f32,
    pub(crate) params: [f32; FILTER_PARAMS],
}

/// The filter of each session that set one. A render shows the top one over everything it drew.
static FILTERS: Owned<Filter> = Owned::new();
static FILTERED: AtomicBool = AtomicBool::new(false);

/// Kind 0 or a strength of 0 clears the owner's filter. `params` past [`FILTER_PARAMS`] are ignored, missing and NaN ones are 0.
pub fn set_filter(owner: usize, kind: u32, strength: f32, params: &[f32]) {
    let filter = (kind != 0 && strength > 0.0).then(|| {
        let mut values = [0.0; FILTER_PARAMS];
        for (value, param) in values.iter_mut().zip(params) {
            *value = if param.is_nan() { 0.0 } else { *param };
        }
        Filter { kind, strength: strength.min(1.0), params: values }
    });
    FILTERS.set(owner, filter, |filters| FILTERED.store(!filters.is_empty(), Ordering::Release));
}

pub fn clear_filter(owner: usize) {
    set_filter(owner, 0, 0.0, &[]);
}

pub(crate) fn current_filter() -> Option<Filter> {
    if !FILTERED.load(Ordering::Acquire) {
        return None;
    }
    FILTERS.top()
}

const SCANLINE_ROWS: usize = 4096;
const VIGNETTE_SIDE: usize = 64;

/// The size of the texture one full-screen quad stretches over the window: a tint is one pixel, scanlines one column of
/// window rows, a vignette a small grid the sampler smooths.
pub(crate) fn filter_size(kind: u32, window_height: u32) -> (usize, usize) {
    match kind {
        filter_kind::SCANLINE => (1, (window_height as usize).clamp(2, SCANLINE_ROWS)),
        filter_kind::VIGNETTE => (VIGNETTE_SIDE, VIGNETTE_SIDE),
        _ => (1, 1),
    }
}

fn channel(value: f32) -> u32 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u32
}

fn black(alpha: f32) -> u32 {
    channel(alpha) << 24
}

/// RGBA pixels (R in the low byte, straight alpha) of a filter at `size`. A tint takes red, green, blue and alpha from
/// its params (black and opaque when all are 0), scanlines darken every second window row, a vignette darkens toward
/// the corners.
pub(crate) fn filter_pixels(filter: &Filter, size: (usize, usize)) -> Vec<u32> {
    let strength = filter.strength;
    match filter.kind {
        filter_kind::TINT => {
            let [red, green, blue, alpha] = filter.params;
            let alpha = if filter.params == [0.0; FILTER_PARAMS] { 1.0 } else { alpha };
            vec![channel(red) | channel(green) << 8 | channel(blue) << 16 | channel(alpha * strength) << 24; size.0 * size.1]
        }
        filter_kind::SCANLINE => (0..size.1).map(|row| if row % 2 == 1 { black(strength) } else { 0 }).collect(),
        filter_kind::VIGNETTE => {
            let centered = |index: usize| (index as f32 + 0.5) / size.0 as f32 * 2.0 - 1.0;
            (0..size.0 * size.1)
                .map(|at| {
                    let (x, y) = (centered(at % size.0), centered(at / size.0));
                    let edge = ((x * x + y * y).sqrt() / std::f32::consts::SQRT_2).clamp(0.0, 1.0);
                    let ramp = ((edge - 0.4) / 0.6).clamp(0.0, 1.0);
                    black(strength * ramp * ramp * (3.0 - 2.0 * ramp))
                })
                .collect()
        }
        _ => vec![0; size.0 * size.1],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawError {
    NoFrameHook,
    TextOutside,
    PixelsOutside,
    ImageSize,
    NoDevice,
    NoComposer,
    SharedTexture,
    OffGameThread,
    NoScreen,
    OutOfMemory,
    NoFont,
    NoFontFamily,
    NoTextEngine,
    GameFontOutside,
}

impl DrawError {
    pub fn message(self) -> &'static str {
        match self {
            Self::NoFrameHook => "the frame hook is not installed",
            Self::TextOutside => "a text shape names bytes outside the text",
            Self::PixelsOutside => "an image shape names bytes outside the pixels",
            Self::ImageSize => "an image shape's data_len is not extra1 * extra2 * 4 of positive extra1 and extra2",
            Self::NoDevice => {
                "the game's Direct3D 11 device is not known yet: this call started taking it at the game's next screen update; call again after that update"
            }
            Self::NoComposer => "the game renders without Direct3D 11, or its Direct3D 11 device cannot draw the shared texture",
            Self::OutOfMemory => "not enough memory for a copy of the pixels",
            Self::SharedTexture => "the game's device could not open a texture by the handle",
            Self::OffGameThread => "the game's fonts can be measured on the game's thread only: call from a frame, loop or input callback",
            Self::NoScreen => "the size the game renders at is not known yet: it is from the game's first screen update on",
            Self::NoFont => "the session has set no font of the shape's font number: set it with bwr_font_set",
            Self::NoFontFamily => "no font family installed in Windows has the name",
            Self::NoTextEngine => "DirectWrite 2 (Windows 8.1 and later) cannot be loaded in this process",
            Self::GameFontOutside => {
                "the game's fonts are measured by the game's own font functions on its thread, which another process cannot run: measure text in a font of bwr_font_set, or from a session inside the game"
            }
        }
    }
}

fn within(shape: &DrawShape, bytes: usize) -> bool {
    (shape.data_offset as usize).checked_add(shape.data_len as usize).is_some_and(|end| end <= bytes)
}

/// Fails when a text shape names bytes outside `text` or an image shape names bytes outside `pixels` or a size other
/// than its `extra1` by `extra2` pixels.
pub(crate) fn check(shapes: &[DrawShape], text: &[u8], pixels: &[u8]) -> Result<(), DrawError> {
    for shape in shapes {
        match shape.kind {
            shape_kind::TEXT if !within(shape, text.len()) => return Err(DrawError::TextOutside),
            shape_kind::IMAGE => {
                if shape.extra1 <= 0 || shape.extra2 <= 0 || i64::from(shape.extra1) * i64::from(shape.extra2) * 4 != i64::from(shape.data_len) {
                    return Err(DrawError::ImageSize);
                }
                if !within(shape, pixels.len()) {
                    return Err(DrawError::PixelsOutside);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Fails, leaving the owner's list, as [`check`] does, or when the memory cannot hold a copy of new `pixels`; the image
/// blocks share the list's copy. `palette` lists hold game palette indices; the others hold RGBA and take `text_colors`.
pub(crate) fn set(
    owner: usize,
    shapes: &[DrawShape],
    text: &[u8],
    pixels: &[u8],
    palette: bool,
    sharp: bool,
    text_colors: &[u32; TEXT_COLORS],
) -> Result<(), DrawError> {
    check(shapes, text, pixels)?;
    // The render takes the lock too, so the list is compared and copied outside it; one owner sets from one thread.
    let current = lock(&LISTS).iter().find(|(key, _)| *key == owner).map(|(_, list)| Arc::clone(list));
    let current = match current {
        Some(current) => current,
        None if shapes.is_empty() => return Ok(()),
        None => Arc::new(DrawList::new(owner)),
    };
    let same_pixels = current.pixels[..] == *pixels;
    if same_pixels
        && current.shapes == shapes
        && current.text[..] == *text
        && current.palette == palette
        && current.sharp == sharp
        && current.text_colors == *text_colors
    {
        return Ok(());
    }
    let (pixels, pixels_id) = if same_pixels { (Arc::clone(&current.pixels), current.pixels_id) } else { (Arc::new(copied(pixels)?), next_serial()) };
    let text = Arc::new(text.to_vec());
    let list = DrawList { shapes: shapes.to_vec(), text, pixels, pixels_id, palette, sharp, text_colors: *text_colors, ..DrawList::new(owner) };
    let blocks = list.inline_keys();
    let mut lists = lock(&LISTS);
    if !same_pixels || blocks != current.inline_keys() {
        let images = blocks.into_iter().filter_map(|key| Some(((owner, key), Arc::new(list.inline_image(key)?))));
        let shown = lock(&SHOWN_PIXELS);
        let unused = |pixels: u64| pixels != pixels_id && !shown.contains(&(owner, pixels));
        lock(&IMAGES).replace(|(known, key)| *known == owner && matches!(*key, ImageKey::Inline { pixels, .. } if unused(pixels)), images);
    }
    let list = Arc::new(list);
    match lists.iter().position(|(key, _)| *key == owner) {
        Some(index) => lists[index].1 = list,
        None => lists.push((owner, list)),
    }
    changed(&lists);
    Ok(())
}

/// The lists to draw now; their pixels are shown from here on.
fn taken_lists() -> Vec<Arc<DrawList>> {
    let lists = lock(&LISTS);
    let mut shown = lock(&SHOWN_PIXELS);
    for (owner, list) in lists.iter() {
        if !shown.contains(&(*owner, list.pixels_id)) {
            shown.push((*owner, list.pixels_id));
        }
    }
    lists.iter().map(|(_, list)| Arc::clone(list)).collect()
}

/// Lets go of the image blocks of the pixels the lists of a render no longer show and no session's list holds; `last`
/// the pixels the render before showed.
fn show_pixels(lists: &[Arc<DrawList>], last: &mut Vec<(usize, u64)>) {
    let mut now: Vec<(usize, u64)> = Vec::new();
    for list in lists {
        let going = list.live.iter().map(|live| live.pixels).filter(|pixels| *pixels != 0);
        for pixels in std::iter::once(list.pixels_id).chain(going) {
            if !now.contains(&(list.owner, pixels)) {
                now.push((list.owner, pixels));
            }
        }
    }
    if now == *last {
        return;
    }
    let dropped: Vec<(usize, u64)> = {
        let lists = lock(&LISTS);
        let mut shown = lock(&SHOWN_PIXELS);
        let held = |entry: &(usize, u64)| now.contains(entry) || lists.iter().any(|(owner, list)| (*owner, list.pixels_id) == *entry);
        let dropped = shown.iter().filter(|entry| !held(entry)).copied().collect();
        shown.retain(held);
        dropped
    };
    if !dropped.is_empty() {
        lock(&IMAGES).replace(|(owner, key)| matches!(*key, ImageKey::Inline { pixels, .. } if dropped.contains(&(*owner, pixels))), []);
    }
    *last = now;
}

#[cfg(test)]
pub(crate) fn lists_now() -> Vec<(usize, Vec<DrawShape>, Vec<u8>)> {
    lock(&LISTS).iter().map(|(owner, list)| (*owner, list.shapes.clone(), list.text.to_vec())).collect()
}

#[cfg(test)]
pub(crate) fn hidden_now() -> u32 {
    HIDDEN.load(Ordering::Acquire)
}

pub fn remove(owner: usize) {
    let mut lists = lock(&LISTS);
    lists.retain(|(key, _)| *key != owner);
    changed(&lists);
}

/// What the canvas depends on counts only the shapes drawn into it: the quads are placed anew on every screen update.
fn changed(lists: &[(usize, Arc<DrawList>)]) {
    let shapes = || lists.iter().flat_map(|(_, list)| list.shapes.iter().map(move |shape| (list, shape)));
    let placed = shapes().filter(|(list, shape)| !list.quad(shape)).fold(0, |placed, (_, shape)| {
        placed
            | match shape.coordinates {
                coordinates::MAP | coordinates::MAP_ANCHOR => placed::MAP,
                coordinates::MOUSE => placed::MOUSE,
                _ => 0,
            }
    });
    PLACED.store(placed, Ordering::Release);
    let mut wanted = anchor::Wanted::default();
    for (list, shape) in shapes().filter(|(_, shape)| shape.target != target::NONE) {
        wanted.add(shape.target, shape.target_id, anchor::screen_name(shape, &list.text));
    }
    anchor::set_lists(wanted);
    if shapes().any(|(list, shape)| list.quad(shape)) {
        DEVICE_WANTED.store(true, Ordering::Release);
    }
    SHAPES.store(shapes().count(), Ordering::Release);
    GENERATION.fetch_add(1, Ordering::Release);
}

const WHITE_ROW: usize = 2;

/// What a text's glyphs are drawn in: a text color code, the color the game gives a code whatever the list's
/// `text_colors`, or a color of the text's own. The invisible codes are [`text_code::INVISIBLE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Pen {
    Code(u8),
    Game(u8),
    Own(u32),
}

impl Pen {
    pub(crate) fn of_code(code: u32) -> Self {
        match code {
            text_code::INVISIBLE | text_code::INVISIBLE2 => Self::Code(text_code::INVISIBLE as u8),
            code => Self::Code(code as u8),
        }
    }

    pub(crate) fn visible(self) -> bool {
        self != Self::Code(text_code::INVISIBLE as u8)
    }
}

/// The pixel colors of one list: game palette indices through the current palette, or RGBA colors with text shaded as
/// the game's white text. Records the palette indices it reads.
pub(crate) struct Colors<'a> {
    palette: &'a Palette,
    font: &'a FontColors,
    used: &'a Cell<[u64; 4]>,
    shades: Option<Shades>,
}

/// An RGBA list's text colors by code, 0 for the game's, and the brightness of the steps of the game's white text.
struct Shades {
    codes: [u32; TEXT_COLORS],
    steps: [u32; 8],
}

impl<'a> Colors<'a> {
    pub(crate) fn new(list: &DrawList, game: GameColors<'a>, used: &'a Cell<[u64; 4]>) -> Self {
        let GameColors { palette, font } = game;
        let mut colors = Self { palette, font, used, shades: None };
        if !list.palette {
            let steps = font[WHITE_ROW].map(|index| brightness(colors.index(index)));
            colors.shades = Some(Shades { codes: list.text_colors, steps });
        }
        colors
    }

    fn index(&self, index: u8) -> u32 {
        let mut used = self.used.get();
        used[usize::from(index >> 6)] |= 1 << (index & 63);
        self.used.set(used);
        self.palette[usize::from(index)]
    }

    pub(crate) fn shape(&self, color: u32) -> u32 {
        match self.shades {
            Some(_) => color,
            None => self.index(color as u8),
        }
    }

    /// The pen a text shape of `color` starts in: its own color in an RGBA list, else the game's default text color.
    pub(crate) fn pen(&self, color: u32) -> Pen {
        match self.shades {
            Some(_) if color != 0 => Pen::Own(color),
            Some(_) => Pen::Game(text_code::DEFAULT as u8),
            None => Pen::Code(text_code::DEFAULT as u8),
        }
    }

    /// The color of step `step` of a bitmap glyph's pixels; step 1 is the color a TrueType glyph takes.
    pub(crate) fn glyph(&self, pen: Pen, step: u8) -> u32 {
        let step = usize::from(step);
        let code = match pen {
            Pen::Own(rgba) => return self.shaded(rgba, step),
            Pen::Code(code) | Pen::Game(code) => usize::from(code),
        };
        if code == text_code::INVISIBLE as usize {
            return self.index(INVISIBLE_PIXELS[step]);
        }
        match &self.shades {
            Some(shades) if matches!(pen, Pen::Code(_)) && shades.codes[code] != 0 => self.shaded(shades.codes[code], step),
            _ => self.index(self.font[usize::from(COLOR_ROWS[code])][step]),
        }
    }

    fn shaded(&self, rgba: u32, step: usize) -> u32 {
        match &self.shades {
            Some(shades) => shade(rgba, shades.steps[step], shades.steps[1]),
            None => rgba,
        }
    }
}

fn brightness(rgba: u32) -> u32 {
    (rgba & 0xff) + (rgba >> 8 & 0xff) + (rgba >> 16 & 0xff)
}

fn shade(rgba: u32, brightness: u32, base: u32) -> u32 {
    let channel = |shift: u32| ((rgba >> shift & 0xff) * brightness / base.max(1)).min(0xff) << shift;
    channel(0) | channel(8) | channel(16) | rgba & 0xff00_0000
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Vertex {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    rgba: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ink {
    Canvas,
    Layer { sheet: usize },
    Filter,
    Glyphs { font: usize, page: u32 },
    Atlas { page: usize },
    Letters { page: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    ink: Ink,
    place: Depth,
    first: usize,
    quads: usize,
}

/// The game screen in game pixels, the window pixels it is drawn into, where the map and the cursor lie on it, and
/// where the targets shapes are placed on lie.
#[derive(Clone, Debug, PartialEq)]
struct View {
    width: f64,
    height: f64,
    window: (f64, f64),
    place: bitmap::View,
    targets: Option<Arc<anchor::Frame>>,
}

type Point = (f64, f64);

/// The pixels a list measures in: the game screen's, or the window's for a window-resolution list; `text` the list's
/// text, which names the screens of the controls its shapes are placed on.
struct Space<'a> {
    view: &'a View,
    sharp: bool,
    text: &'a [u8],
    pixels: u64,
}

impl<'a> Space<'a> {
    fn of(view: &'a View, list: &'a DrawList) -> Self {
        Self { view, sharp: list.sharp, text: &list.text, pixels: list.pixels_id }
    }

    /// Where a shape placed on a target starts, in the list's pixels; `None` while it is not drawn.
    fn anchor(&self, shape: &DrawShape) -> Option<anchor::Anchor> {
        let found = self.view.targets.as_deref()?.anchor(shape, anchor::screen_name(shape, self.text))?;
        let (x, y) = self.to_window();
        Some(anchor::Anchor { at: [found.at[0] / x, found.at[1] / y], span: [found.span[0] / x, found.span[1] / y], ..found })
    }

    /// The point (`x`, `y`) of a shape: from its target's point, or past its span when `far`, for a shape placed on a
    /// target, else in its coordinates.
    fn placed(&self, anchor: Option<&anchor::Anchor>, shape: &DrawShape, x: f64, y: f64, far: bool) -> Point {
        match anchor {
            Some(anchor) => {
                let span = if far { anchor.span } else { [0.0; 2] };
                (anchor.at[0] + span[0] + x, anchor.at[1] + span[1] + y)
            }
            None => self.point(shape, x, y),
        }
    }

    /// The point a text shape starts at, moved as its look says, and the turn its target and its look add; `None`
    /// while it is not drawn.
    fn origin(&self, shape: &DrawShape, live: &Live) -> Option<(Point, f64)> {
        let [x, y] = [live.exact[0], live.exact[1]];
        let offset = live.look.offset;
        let (point, turn) = match shape.target {
            target::NONE => (self.point(shape, x, y), 0.0),
            _ => {
                let anchor = self.anchor(shape)?;
                (self.placed(Some(&anchor), shape, x, y, false), anchor.turn)
            }
        };
        Some(((point.0 + offset[0], point.1 + offset[1]), turn + live.look.turn))
    }

    fn size(&self) -> Point {
        if self.sharp {
            self.view.window
        } else {
            (self.view.width, self.view.height)
        }
    }

    /// The list's pixels to a game pixel.
    fn unit(&self) -> Point {
        let (width, height) = self.size();
        (width / self.view.width, height / self.view.height)
    }

    fn on_map(&self, x: f64, y: f64) -> Point {
        let (place, unit) = (&self.view.place, self.unit());
        let zoom = f64::from(place.zoom);
        ((x - f64::from(place.map.0)) * zoom * unit.0, (y - f64::from(place.map.1)) * zoom * unit.1)
    }

    /// A canvas list places whole pixels as the canvas does, and the rest of a moving shape's place on top.
    fn point(&self, shape: &DrawShape, x: f64, y: f64) -> Point {
        if !self.sharp {
            let (whole_x, whole_y) = (x.round(), y.round());
            let (left, top) = self.view.place.place(shape, whole_x as i32, whole_y as i32);
            let scale = if shape.coordinates == coordinates::MAP { f64::from(self.view.place.zoom) } else { 1.0 };
            return (left as f64 + (x - whole_x) * scale, top as f64 + (y - whole_y) * scale);
        }
        let from = match shape.coordinates {
            coordinates::MAP => return self.on_map(x, y),
            coordinates::MOUSE => self.mouse(),
            coordinates::MAP_ANCHOR => self.on_map(f64::from(shape.anchor_x), f64::from(shape.anchor_y)),
            _ => (0.0, 0.0),
        };
        (from.0 + x, from.1 + y)
    }

    fn mouse(&self) -> Point {
        let (mouse, unit) = (self.view.place.mouse, self.unit());
        (f64::from(mouse.0) * unit.0, f64::from(mouse.1) * unit.1)
    }

    fn length(&self, shape: &DrawShape, length: f64) -> f64 {
        if shape.target != target::NONE {
            return length;
        }
        match (self.sharp, shape.coordinates) {
            (false, coordinates::MAP) if length.fract() == 0.0 => self.view.place.length(coordinates::MAP, length as i64) as f64,
            (_, coordinates::MAP) => length * f64::from(self.view.place.zoom) * if self.sharp { self.unit().1 } else { 1.0 },
            (_, _) => length,
        }
    }

    fn vertex(&self, (x, y): Point, (u, v): (f32, f32), rgba: u32) -> Vertex {
        let (width, height) = self.size();
        Vertex { x: (x / width) as f32, y: (1.0 - y / height) as f32, u, v, rgba }
    }

    /// Window pixels to one of the list's pixels.
    fn to_window(&self) -> Point {
        let (width, height) = self.size();
        (self.view.window.0 / width, self.view.window.1 / height)
    }
}

/// How the renderer draws a shape other than text, in the pixels of its list's space, or what it does to the shapes after
/// it. An outline's `stroke` is its width inside the edge; `None` fills. `turn` is degrees clockwise around the middle,
/// an `arc` the start and the sweep (0 to 360, not 0) in degrees clockwise from the top, a `slice` the band of image
/// pixels each edge keeps and its width in the list's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Figure {
    Rect { from: Point, to: Point, stroke: Option<f64>, radius: f64, feather: f64, turn: f64 },
    Triangle { corners: [Point; 3], stroke: Option<f64> },
    Ellipse { center: Point, radii: Point, stroke: Option<f64>, feather: f64, arc: Option<(f64, f64)> },
    Line { from: Point, to: Point, stroke: f64 },
    Image { key: ImageKey, source: Option<[f64; 4]>, from: Point, to: Point, turn: f64, slice: Option<(f64, f64)> },
    Clip(Option<(Point, Point)>),
    Opacity(f64),
}

/// A figure's color, the color it fades to along `angle` (degrees) and its dashes `on` long every `period`, in the
/// pixels of its list.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Style {
    rgba: u32,
    fade: Option<u32>,
    angle: f64,
    dash: Option<(f64, f64)>,
    /// The blur of the screen under a glass shape in the pixels of its list, and how far it is darkened and grayed.
    backdrop: Option<(f64, f32, f32)>,
}

impl Style {
    fn of(shape: &DrawShape, colors: &Colors) -> Self {
        let rgba = match shape.kind {
            shape_kind::IMAGE => u32::MAX,
            shape_kind::CLIP | shape_kind::OPACITY => 0,
            _ => colors.shape(shape.color),
        };
        let paints = matches!(shape.kind, shape_kind::BOX | shape_kind::TRIANGLE | shape_kind::CIRCLE | shape_kind::ELLIPSE | shape_kind::LINE);
        let fade = (shape.color2 != 0 && paints).then(|| colors.shape(shape.color2));
        let gap = if shape.gap > 0 { shape.gap } else { shape.dash };
        let dash = (shape.dash > 0).then(|| (f64::from(shape.dash), f64::from(shape.dash + gap)));
        let glass = matches!(shape.kind, shape_kind::BOX | shape_kind::CIRCLE | shape_kind::ELLIPSE) && shape.backdrop_blur > 0;
        let backdrop = glass.then(|| {
            let share = |byte: u8| f32::from(byte) / 255.0;
            (f64::from(shape.backdrop_blur), share(shape.backdrop_darken), share(shape.backdrop_desaturate))
        });
        Self { rgba, fade, angle: f64::from(shape.angle), dash, backdrop }
    }
}

impl Figure {
    /// The figure of `shape` drawn with `live`, placed on `anchor` when it is on a target.
    fn of(shape: &DrawShape, live: &Live, anchor: Option<&anchor::Anchor>, space: &Space) -> Option<Self> {
        let [x1, y1, x2, y2, extra1, extra2, _, _, radius, feather, stroke] = live.exact;
        let at = |x: f64, y: f64| space.placed(anchor, shape, x, y, false);
        let far = |x: f64, y: f64| space.placed(anchor, shape, x, y, true);
        let centered = |(x, y): Point| (x + 0.5, y + 0.5);
        let span = anchor.map_or([0.0; 2], |anchor| anchor.span);
        let stroke = stroke.max(1.0);
        let outline = (shape.solid == 0).then_some(stroke);
        let feather = feather.max(0.0);
        let turn = f64::from(shape.rotation) + anchor.map_or(0.0, |anchor| anchor.turn) + live.look.turn;
        let slice = (shape.slice > 0).then(|| (f64::from(shape.slice), space.length(shape, f64::from(shape.slice))));
        let image = |key| Self::Image { key, source: source(shape), from: at(x1, y1), to: far(x2, y2), turn, slice };
        let figure = match shape.kind {
            shape_kind::BOX => {
                let radius = space.length(shape, radius.max(0.0));
                Self::Rect { from: at(x1, y1), to: far(x2, y2), stroke: outline, radius, feather, turn }
            }
            shape_kind::TRIANGLE => {
                Self::Triangle { corners: [centered(at(x1, y1)), centered(far(x2, y2)), centered(far(extra1, extra2))], stroke: outline }
            }
            shape_kind::CIRCLE | shape_kind::ELLIPSE => {
                let across = space.length(shape, extra1) + 0.5 + span[0];
                let down = if shape.kind == shape_kind::CIRCLE { across } else { space.length(shape, extra2) + 0.5 + span[1] };
                let arc = arc(shape).map(|(start, sweep)| ((start + live.look.turn).rem_euclid(360.0), sweep));
                Self::Ellipse { center: centered(at(x1, y1)), radii: (across, down), stroke: outline, feather, arc }
            }
            shape_kind::DOT => {
                let (x, y) = at(x1, y1);
                Self::Rect { from: (x, y), to: (x + 1.0, y + 1.0), stroke: None, radius: 0.0, feather: 0.0, turn: 0.0 }
            }
            shape_kind::LINE => Self::Line { from: centered(at(x1, y1)), to: centered(far(x2, y2)), stroke },
            shape_kind::IMAGE => image(ImageKey::inline(shape, if live.pixels != 0 { live.pixels } else { space.pixels })),
            shape_kind::SPRITE => image(ImageKey::Set(shape.image)),
            shape_kind::CLIP => Self::Clip((x1 != x2 && y1 != y2).then(|| (at(x1, y1), far(x2, y2)))),
            shape_kind::OPACITY => Self::Opacity(f64::from(shape.color >> 24) / 255.0 * live.look.alpha),
            _ => return None,
        };
        let figure = figure.looked(&live.look);
        Some(match (anchor.is_some_and(|anchor| anchor.kept), figure.area()) {
            (true, Some(area)) => {
                let (width, height) = space.size();
                let inward = |low: f64, high: f64, size: f64| {
                    if low < 0.0 {
                        -low
                    } else if high > size {
                        (size - high).max(-low)
                    } else {
                        0.0
                    }
                };
                figure.shifted((inward(area[0], area[2], width), inward(area[1], area[3], height)))
            }
            _ => figure,
        })
    }

    /// The figure sized by the look's scale around its middle and moved by its offset. A clip moves with the shapes it
    /// cuts; an opacity moves nothing.
    fn looked(self, look: &Pose) -> Self {
        let figure = match (look.scale != 1.0, self.area()) {
            (true, Some(area)) => {
                let middle = ((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0);
                let at = |(x, y): Point| (middle.0 + (x - middle.0) * look.scale, middle.1 + (y - middle.1) * look.scale);
                match self {
                    Self::Rect { from, to, stroke, radius, feather, turn } => {
                        Self::Rect { from: at(from), to: at(to), stroke, radius: radius * look.scale, feather, turn }
                    }
                    Self::Triangle { corners, stroke } => Self::Triangle { corners: corners.map(at), stroke },
                    Self::Ellipse { center, radii, stroke, feather, arc } => {
                        Self::Ellipse { center, radii: (radii.0 * look.scale, radii.1 * look.scale), stroke, feather, arc }
                    }
                    Self::Line { from, to, stroke } => Self::Line { from: at(from), to: at(to), stroke },
                    Self::Image { key, source, from, to, turn, slice } => Self::Image { key, source, from: at(from), to: at(to), turn, slice },
                    other => other,
                }
            }
            _ => self,
        };
        let [x, y] = look.offset;
        if x == 0.0 && y == 0.0 {
            figure
        } else {
            figure.shifted((x, y))
        }
    }

    /// The figure moved by `by` pixels of its list.
    fn shifted(self, by: Point) -> Self {
        let at = |(x, y): Point| (x + by.0, y + by.1);
        match self {
            Self::Rect { from, to, stroke, radius, feather, turn } => Self::Rect { from: at(from), to: at(to), stroke, radius, feather, turn },
            Self::Triangle { corners, stroke } => Self::Triangle { corners: corners.map(at), stroke },
            Self::Ellipse { center, radii, stroke, feather, arc } => Self::Ellipse { center: at(center), radii, stroke, feather, arc },
            Self::Line { from, to, stroke } => Self::Line { from: at(from), to: at(to), stroke },
            Self::Image { key, source, from, to, turn, slice } => Self::Image { key, source, from: at(from), to: at(to), turn, slice },
            Self::Clip(area) => Self::Clip(area.map(|(a, b)| (at(a), at(b)))),
            Self::Opacity(alpha) => Self::Opacity(alpha),
        }
    }

    /// Prims in window pixels of a figure `scale` window pixels to a pixel of its list, its alpha multiplied by `opacity`.
    fn prims(&self, owner: usize, style: &Style, opacity: f64, scale: Point, prims: &mut Vec<Prim>) {
        let unit = |rgba: u32| {
            let [red, green, blue, alpha] = rgba.to_le_bytes().map(|channel| f32::from(channel) / 255.0);
            [red, green, blue, alpha * opacity as f32]
        };
        let color = unit(style.rgba);
        let point = |(x, y): Point| [(x * scale.0) as f32, (y * scale.1) as f32];
        let rect = |a: Point, b: Point| {
            let (a, b) = (point(a), point(b));
            [a[0], a[1], b[0], b[1]]
        };
        let length = |length: f64| (length * scale.1) as f32;
        let paint = |bounds: [f32; 4]| match style.fade {
            Some(fade) => Paint { color, fade: unit(fade), ramp: ramp(bounds, style.angle) },
            None => Paint::solid(color),
        };
        let dash = |path: f32, closed: bool| style.dash.map_or(Dash::default(), |(on, period)| even(length(on), length(period), path, closed));
        match *self {
            Self::Rect { from, to, stroke, radius, feather, turn } => {
                let (rect, radius, stroke) = (rect(from, to), length(radius), stroke.map_or(0.0, length));
                let dash = if stroke > 0.0 { dash(box_outline(rect, radius, stroke), true) } else { Dash::default() };
                let (feather, turn) = (length(feather), turn.to_radians() as f32);
                if let Some((blur, darken, desaturate)) = style.backdrop {
                    let blur = length(blur);
                    prims.push(Prim::Backdrop { rect, radius, feather, turn, round: false, blur, darken, desaturate, at: [0.0; 2] });
                }
                prims.push(Prim::RoundRect { rect, radius, stroke, feather, turn, paint: paint(rect), dash });
            }
            Self::Triangle { corners, stroke: None } => {
                let points = corners.map(point);
                prims.push(Prim::Triangle { points, paint: paint(bounds(&points)) });
            }
            Self::Triangle { corners, stroke: Some(stroke) } => {
                let points = corners.map(point);
                let sides = [(0, 1), (1, 2), (2, 0)];
                let side = |(from, to): (usize, usize)| (points[to][0] - points[from][0]).hypot(points[to][1] - points[from][1]);
                let pattern = dash(sides.into_iter().map(side).sum(), true);
                let mut phase = 0.0;
                for (from, to) in sides {
                    let dash = if pattern.period > 0.0 { Dash { phase, ..pattern } } else { pattern };
                    let paint = paint(bounds(&points));
                    prims.push(Prim::Line { from: points[from], to: points[to], width: length(stroke), paint, dash });
                    phase += side((from, to));
                }
            }
            Self::Ellipse { center, radii, stroke, feather, arc } => {
                let rect = rect((center.0 - radii.0, center.1 - radii.1), (center.0 + radii.0, center.1 + radii.1));
                if let Some((blur, darken, desaturate)) = style.backdrop {
                    let (blur, feather) = (length(blur), length(feather));
                    prims.push(Prim::Backdrop { rect, radius: 0.0, feather, turn: 0.0, round: true, blur, darken, desaturate, at: [0.0; 2] });
                }
                let stroke = stroke.map_or(0.0, length);
                let arc = arc.map_or([0.0; 2], |(start, sweep)| [start.to_radians() as f32, sweep.to_radians() as f32]);
                let dash = if stroke > 0.0 { dash(ellipse_outline(rect, stroke, arc), arc[1] == 0.0) } else { Dash::default() };
                prims.push(Prim::Ellipse { rect, stroke, feather: length(feather), arc, paint: paint(rect), dash });
            }
            Self::Line { from, to, stroke } => {
                let (from, to) = (point(from), point(to));
                let line = [from[0], from[1], to[0], to[1]];
                let dash = dash((to[0] - from[0]).hypot(to[1] - from[1]), false);
                prims.push(Prim::Line { from, to, width: length(stroke), paint: paint(line), dash });
            }
            Self::Image { key, source, from, to, turn, slice } => {
                let source = source.map(|source| source.map(|edge| edge as f32));
                let slice = slice.map_or([0.0; 3], |(texels, size)| [texels as f32, (size * scale.0) as f32, (size * scale.1) as f32]);
                let turn = turn.to_radians() as f32;
                prims.push(Prim::Image { image: (owner, key), source, target: rect(from, to), color, turn, slice });
            }
            Self::Clip(area) => prims.push(Prim::Clip(area.map(|(a, b)| rect(a, b)))),
            Self::Opacity(_) => {}
        }
    }

    /// The rectangle a figure that draws lies in before it turns, left, top, right and bottom.
    fn area(&self) -> Option<[f64; 4]> {
        let span = |a: Point, b: Point| [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)];
        Some(match *self {
            Self::Rect { from, to, .. } | Self::Line { from, to, .. } | Self::Image { from, to, .. } => span(from, to),
            Self::Triangle { corners: [a, b, c], .. } => {
                let [left, top, right, bottom] = span(a, b);
                [left.min(c.0), top.min(c.1), right.max(c.0), bottom.max(c.1)]
            }
            Self::Ellipse { center, radii, .. } => span((center.0 - radii.0, center.1 - radii.1), (center.0 + radii.0, center.1 + radii.1)),
            Self::Clip(_) | Self::Opacity(_) => return None,
        })
    }

    fn turn(&self) -> Option<f64> {
        match *self {
            Self::Rect { turn, .. } | Self::Image { turn, .. } => Some(turn),
            _ => None,
        }
    }
}

/// The `source_*` rectangle of an image shape as left, top, right and bottom; `None` for the whole image.
fn source(shape: &DrawShape) -> Option<[f64; 4]> {
    let [x, y, width, height] = [shape.source_x, shape.source_y, shape.source_width, shape.source_height].map(f64::from);
    (shape.source_width != 0 || shape.source_height != 0).then_some([x, y, x + width, y + height])
}

/// The arc of a circle or ellipse as a start from 0 to 360 and a sweep clockwise; `None` for all of it.
fn arc(shape: &DrawShape) -> Option<(f64, f64)> {
    let sweep = f64::from(shape.arc_sweep);
    (sweep != 0.0 && sweep.abs() < 360.0).then(|| ((f64::from(shape.arc_start) + sweep.min(0.0)).rem_euclid(360.0), sweep.abs()))
}

fn bounds(points: &[[f32; 2]]) -> [f32; 4] {
    points.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |[left, top, right, bottom], [x, y]| {
        [left.min(*x), top.min(*y), right.max(*x), bottom.max(*y)]
    })
}

/// Where a fade along `angle` degrees starts and ends over the rectangle `rect`: the rectangle's farthest points along
/// that direction.
fn ramp(rect: [f32; 4], angle: f64) -> [f32; 4] {
    let (sin, cos) = angle.to_radians().sin_cos();
    let (sin, cos) = (sin as f32, cos as f32);
    let center = [(rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5];
    let half = [(rect[2] - rect[0]).abs() * 0.5, (rect[3] - rect[1]).abs() * 0.5];
    let reach = half[0] * cos.abs() + half[1] * sin.abs();
    [center[0] - cos * reach, center[1] - sin * reach, center[0] + cos * reach, center[1] + sin * reach]
}

/// Dashes `on` long every `period` stretched evenly over a path `length` long: a closed path holds a whole number of
/// periods, an open one starts and ends on a dash.
fn even(on: f32, period: f32, length: f32, closed: bool) -> Dash {
    if on <= 0.0 || period <= on || length <= 0.0 {
        return Dash::default();
    }
    let span = if closed {
        (length / period).round().max(1.0) * period
    } else {
        let gap = period - on;
        (((length + gap) / period).round().max(1.0)) * period - gap
    };
    let scale = length / span;
    Dash { on: on * scale, period: period * scale, phase: 0.0 }
}

/// The length of the middle line of the outline `stroke` wide of a box `rect` with corners of `radius`.
fn box_outline(rect: [f32; 4], radius: f32, stroke: f32) -> f32 {
    let half = [((rect[2] - rect[0]).abs() * 0.5), ((rect[3] - rect[1]).abs() * 0.5)];
    let radius = radius.min(half[0]).min(half[1]);
    let line = [(half[0] - stroke * 0.5).max(0.0), (half[1] - stroke * 0.5).max(0.0)];
    let curve = (radius - stroke * 0.5).clamp(0.0, line[0].min(line[1]));
    4.0 * (line[0] - curve) + 4.0 * (line[1] - curve) + std::f32::consts::TAU * curve
}

/// The length of the middle line of the outline `stroke` wide of the ellipse in `rect`, over its `arc` (start and
/// sweep in radians, a sweep of 0 for all of it).
fn ellipse_outline(rect: [f32; 4], stroke: f32, arc: [f32; 2]) -> f32 {
    let radii = [((rect[2] - rect[0]).abs() * 0.5 - stroke * 0.5).max(0.0), ((rect[3] - rect[1]).abs() * 0.5 - stroke * 0.5).max(0.0)];
    let (start, sweep) = if arc[1] > 0.0 { (arc[0], arc[1]) } else { (0.0, std::f32::consts::TAU) };
    const STEPS: usize = 256;
    let step = sweep / STEPS as f32;
    (0..STEPS)
        .map(|index| {
            let (sin, cos) = (start + step * (index as f32 + 0.5)).sin_cos();
            (radii[0] * cos).hypot(radii[1] * sin)
        })
        .sum::<f32>()
        * step
}

/// Offsets and advance in game pixels; size and position in atlas pixels ([`Glyphs::pixel_scale`] of them to a game pixel).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Glyph {
    page: u32,
    bearing: [f32; 2],
    size: [f32; 2],
    atlas: [f32; 2],
    advance: f32,
}

trait Glyphs {
    fn glyph(&mut self, font: usize, character: char) -> Option<Glyph>;
    fn line_height(&mut self, font: usize) -> f32;
    fn atlas_size(&self) -> f32;
    /// Atlas pixels per game pixel of a font: the game steps the glyph scale with the window size, not the screen's scale.
    fn pixel_scale(&mut self, font: usize) -> f32;
}

/// Most quads one command draws: its u16 indices count from its first vertex.
const MAX_COMMAND_QUADS: usize = (u16::MAX as usize + 1) / 4;

/// Game screen coordinates (0..1, y up). `place` is where the quads pushed now go among the game's commands.
#[derive(Default)]
struct Mesh {
    quads: Vec<[Vertex; 4]>,
    runs: Vec<Run>,
    place: Depth,
}

impl Mesh {
    fn clear(&mut self) {
        self.quads.clear();
        self.runs.clear();
        self.place = Depth::Console;
    }

    fn canvas(&mut self) {
        let corner = |x: f32, y: f32| Vertex { x, y: 1.0 - y, u: x, v: y, rgba: u32::MAX };
        self.push(Ink::Canvas, [corner(0.0, 0.0), corner(1.0, 0.0), corner(1.0, 1.0), corner(0.0, 1.0)]);
    }

    /// A part of a composed sheet: its rectangle `from` of the sheet laid on the rectangle `to` of the screen, both in
    /// 0..1 from the top left.
    fn layer(&mut self, part: &SheetPart) {
        let ([x0, y0, x1, y1], [u0, v0, u1, v1]) = (part.to, part.from);
        let rgba = 0x00ff_ffff | ((part.alpha.clamp(0.0, 1.0) * 255.0).round() as u32) << 24;
        let corner = |x: f32, y: f32, u: f32, v: f32| Vertex { x, y: 1.0 - y, u, v, rgba };
        self.place = part.place;
        self.push(Ink::Layer { sheet: part.sheet }, [corner(x0, y0, u0, v0), corner(x1, y0, u1, v0), corner(x1, y1, u1, v1), corner(x0, y1, u0, v1)]);
        self.place = Depth::Console;
    }

    fn filter(&mut self) {
        let corner = |x: f32, y: f32| Vertex { x, y: 1.0 - y, u: x, v: y, rgba: u32::MAX };
        self.push(Ink::Filter, [corner(0.0, 0.0), corner(1.0, 0.0), corner(1.0, 1.0), corner(0.0, 1.0)]);
    }

    /// The text shapes of `list` in the TrueType font: all of them while `all`, else the placed ones; the clips and
    /// opacities act on them as on the other shapes the renderer draws: on every text of a window-resolution list, on
    /// the placed text of a game-resolution list.
    fn text(&mut self, list: &DrawList, view: &View, colors: &Colors, glyphs: &mut impl Glyphs, all: bool) {
        let space = Space::of(view, list);
        let mut builder = Builder::new(self, &space);
        for (index, shape) in list.shapes.iter().enumerate() {
            match shape.kind {
                shape_kind::TEXT if shape.font == 0 && (all || placed(shape)) => {
                    let state = (builder.clip, builder.opacity, builder.shift);
                    if !list.sharp && !placed(shape) {
                        (builder.clip, builder.opacity, builder.shift) = (None, 1.0, [0.0; 2]);
                    }
                    builder.mesh.place = Depth::of(shape);
                    builder.shape_text(list, shape, &builder.shifted(list.live(index)), colors, glyphs);
                    builder.mesh.place = Depth::Console;
                    (builder.clip, builder.opacity, builder.shift) = state;
                }
                shape_kind::CLIP | shape_kind::OPACITY => {
                    builder.take_state(shape, list.live(index));
                }
                _ => {}
            }
        }
    }

    /// The shapes of `list` the renderer draws but its text in the game's font, in the list's order, as quads of the
    /// atlas and of the glyph pages: all of a window-resolution list, the sprites and the text in fonts of another.
    fn quads(&mut self, list: &DrawList, view: &View, colors: &Colors, atlas: &Atlas, letters: &mut LetterPages, texts: &mut Texts) {
        let space = Space::of(view, list);
        let mut builder = Builder::new(self, &space);
        for (index, shape) in list.shapes.iter().enumerate().filter(|(_, shape)| list.quad(shape)) {
            builder.mesh.place = Depth::of(shape);
            if matches!(shape.kind, shape_kind::CLIP | shape_kind::OPACITY) {
                builder.take_state(shape, list.live(index));
                continue;
            }
            let live = builder.shifted(list.live(index));
            if in_font(shape) {
                builder.font_text(list, shape, &live, colors, letters, texts);
                continue;
            }
            let anchor = match shape.target {
                target::NONE => None,
                _ => match space.anchor(shape) {
                    Some(anchor) => Some(anchor),
                    None => continue,
                },
            };
            let Some(figure) = Figure::of(shape, &live, anchor.as_ref(), &space) else { continue };
            let opacity = builder.opacity;
            builder.opacity *= live.look.alpha;
            builder.figure(atlas, list.owner, &figure, &Style::of(shape, colors));
            builder.opacity = opacity;
        }
        builder.mesh.place = Depth::Console;
    }

    fn push(&mut self, ink: Ink, quad: [Vertex; 4]) {
        match self.runs.last_mut() {
            Some(run) if run.ink == ink && run.place == self.place && run.quads < MAX_COMMAND_QUADS => run.quads += 1,
            _ => self.runs.push(Run { ink, place: self.place, first: self.quads.len(), quads: 1 }),
        }
        self.quads.push(quad);
    }
}

/// A corner of a quad in the pixels of a list's space, with its atlas point and color.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Corner {
    at: Point,
    uv: (f32, f32),
    rgba: u32,
}

impl Corner {
    fn toward(&self, other: &Self, share: f64) -> Self {
        let mix = |a: f64, b: f64| a + (b - a) * share;
        let uv = (mix(f64::from(self.uv.0), f64::from(other.uv.0)) as f32, mix(f64::from(self.uv.1), f64::from(other.uv.1)) as f32);
        Self { at: (mix(self.at.0, other.at.0), mix(self.at.1, other.at.1)), uv, rgba: blend(self.rgba, other.rgba, share) }
    }
}

fn blend(a: u32, b: u32, share: f64) -> u32 {
    let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
    u32::from_le_bytes(std::array::from_fn(|channel| (f64::from(a[channel]) + (f64::from(b[channel]) - f64::from(a[channel])) * share).round() as u8))
}

/// The part of the convex polygon `corners` inside `clip` (left, top, right, bottom).
fn clipped(corners: &[Corner], clip: [f64; 4]) -> Vec<Corner> {
    let mut polygon = corners.to_vec();
    for edge in 0..4 {
        let (axis, bound, low) = match edge {
            0 => (0, clip[0], true),
            1 => (1, clip[1], true),
            2 => (0, clip[2], false),
            _ => (1, clip[3], false),
        };
        let along = |corner: &Corner| if axis == 0 { corner.at.0 } else { corner.at.1 };
        let inside = |corner: &Corner| if low { along(corner) >= bound } else { along(corner) <= bound };
        let mut kept = Vec::with_capacity(polygon.len() + 2);
        for (index, current) in polygon.iter().enumerate() {
            let previous = &polygon[(index + polygon.len() - 1) % polygon.len()];
            let cross = || previous.toward(current, (bound - along(previous)) / (along(current) - along(previous)));
            match (inside(previous), inside(current)) {
                (true, true) => kept.push(*current),
                (true, false) => kept.push(cross()),
                (false, true) => kept.extend([cross(), *current]),
                (false, false) => {}
            }
        }
        polygon = kept;
    }
    polygon
}

/// A color fading from the builder's to `rgba` between the points `from` and `to`.
#[derive(Clone, Copy, Debug)]
struct Fade {
    from: Point,
    to: Point,
    rgba: u32,
}

/// A turn clockwise by the angle of `sin` and `cos` around `center`.
#[derive(Clone, Copy, Debug)]
struct Turn {
    center: Point,
    sin: f64,
    cos: f64,
}

/// Coordinates are the pixels of the list's space; pixel (x, y) covers [x, x + 1) x [y, y + 1). The list's clip and
/// opacity so far act on every quad, a figure's fade and turn on its own.
struct Builder<'a> {
    mesh: &'a mut Mesh,
    space: &'a Space<'a>,
    rgba: u32,
    fade: Option<Fade>,
    turn: Option<Turn>,
    clip: Option<[f64; 4]>,
    opacity: f64,
    /// How far the last opacity's motion moves the shapes after it.
    shift: [f64; 2],
}

impl<'a> Builder<'a> {
    fn new(mesh: &'a mut Mesh, space: &'a Space<'a>) -> Self {
        Self { mesh, space, rgba: 0, fade: None, turn: None, clip: None, opacity: 1.0, shift: [0.0; 2] }
    }

    fn shifted(&self, live: Live) -> Live {
        let offset = [live.look.offset[0] + self.shift[0], live.look.offset[1] + self.shift[1]];
        Live { look: Pose { offset, ..live.look }, ..live }
    }

    /// Takes a clip or an opacity shape as the list's state from here on.
    fn take_state(&mut self, shape: &DrawShape, live: Live) {
        if shape.kind == shape_kind::OPACITY {
            self.shift = live.look.offset;
        }
        let live = if shape.kind == shape_kind::CLIP { self.shifted(live) } else { live };
        let anchor = match (shape.target, shape.kind) {
            (target::NONE, _) | (_, shape_kind::OPACITY) => None,
            _ => match self.space.anchor(shape) {
                Some(anchor) => Some(anchor),
                None => return,
            },
        };
        if let Some(figure) = Figure::of(shape, &live, anchor.as_ref(), self.space) {
            self.state(&figure);
        }
    }

    /// Takes a clip or an opacity as the list's state from here on; false for a figure that draws.
    fn state(&mut self, figure: &Figure) -> bool {
        match *figure {
            Figure::Clip(area) => self.clip = area.map(|(a, b)| [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]),
            Figure::Opacity(alpha) => self.opacity = alpha,
            _ => return false,
        }
        true
    }

    fn visible(&self, points: &[Point]) -> bool {
        let (mut low_x, mut low_y, mut high_x, mut high_y) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in points {
            low_x = low_x.min(x);
            low_y = low_y.min(y);
            high_x = high_x.max(x);
            high_y = high_y.max(y);
        }
        let (width, height) = self.space.size();
        high_x >= -1.0 && low_x <= width + 1.0 && high_y >= -1.0 && low_y <= height + 1.0
    }

    /// The color at `at` before the figure turns, its alpha multiplied by the opacity.
    fn color_at(&self, at: Point) -> u32 {
        let rgba = match self.fade {
            Some(Fade { from, to, rgba }) => {
                let axis = (to.0 - from.0, to.1 - from.1);
                let length = axis.0 * axis.0 + axis.1 * axis.1;
                let share = if length > 0.0 { (((at.0 - from.0) * axis.0 + (at.1 - from.1) * axis.1) / length).clamp(0.0, 1.0) } else { 0.0 };
                blend(self.rgba, rgba, share)
            }
            None => self.rgba,
        };
        if self.opacity >= 1.0 {
            return rgba;
        }
        let alpha = (f64::from(rgba >> 24) * self.opacity).round() as u32;
        rgba & 0x00ff_ffff | alpha.min(255) << 24
    }

    fn turned(&self, at: Point) -> Point {
        match self.turn {
            Some(Turn { center, sin, cos }) => {
                let (x, y) = (at.0 - center.0, at.1 - center.1);
                (center.0 + x * cos - y * sin, center.1 + x * sin + y * cos)
            }
            None => at,
        }
    }

    /// Four corners at their atlas points, in drawing order around the shape, turned, faded and cut.
    fn quad(&mut self, ink: Ink, corners: [(Point, (f32, f32)); 4]) {
        let corners = corners.map(|(at, uv)| Corner { at: self.turned(at), uv, rgba: self.color_at(at) });
        if !self.visible(&corners.map(|corner| corner.at)) {
            return;
        }
        let vertex = |corner: &Corner| self.space.vertex(corner.at, corner.uv, corner.rgba);
        let Some(clip) = self.clip else {
            let quad = corners.each_ref().map(vertex);
            self.mesh.push(ink, quad);
            return;
        };
        let polygon = clipped(&corners, clip);
        if polygon.len() < 3 {
            return;
        }
        let last = polygon.len() - 1;
        let quads: Vec<[Vertex; 4]> =
            (1..last).step_by(2).map(|at| [&polygon[0], &polygon[at], &polygon[at + 1], &polygon[(at + 2).min(last)]].map(vertex)).collect();
        for quad in quads {
            self.mesh.push(ink, quad);
        }
    }

    /// Four corners in the atlas's white, in drawing order around the shape.
    fn solid(&mut self, atlas: &Atlas, corners: [Point; 4]) {
        let Some(white) = atlas.white() else {
            return;
        };
        self.quad(Ink::Atlas { page: 0 }, corners.map(|corner| (corner, white)));
    }

    fn fill(&mut self, atlas: &Atlas, a: Point, b: Point) {
        let ((left, right), (top, bottom)) = ((a.0.min(b.0), a.0.max(b.0)), (a.1.min(b.1), a.1.max(b.1)));
        self.solid(atlas, [(left, top), (right, top), (right, bottom), (left, bottom)]);
    }

    /// The outline of the rectangle, `stroke` wide inside it, each pixel once.
    fn frame(&mut self, atlas: &Atlas, a: Point, b: Point, stroke: f64) {
        let ((left, right), (top, bottom)) = ((a.0.min(b.0), a.0.max(b.0)), (a.1.min(b.1), a.1.max(b.1)));
        if right - left <= 2.0 * stroke || bottom - top <= 2.0 * stroke {
            return self.fill(atlas, a, b);
        }
        self.fill(atlas, (left, top), (right, top + stroke));
        self.fill(atlas, (left, bottom - stroke), (right, bottom));
        self.fill(atlas, (left, top + stroke), (left + stroke, bottom - stroke));
        self.fill(atlas, (right - stroke, top + stroke), (right, bottom - stroke));
    }

    /// From `a` to `b`, `stroke` wide with square ends, so a line of whole pixels covers both of its end pixels.
    fn line(&mut self, atlas: &Atlas, a: Point, b: Point, stroke: f64) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length = dx.hypot(dy);
        let half = stroke / 2.0;
        let (along, side) = if length > 0.0 {
            ((dx / length * half, dy / length * half), (-dy / length * half, dx / length * half))
        } else {
            ((half, 0.0), (0.0, half))
        };
        let (a, b) = ((a.0 - along.0, a.1 - along.1), (b.0 + along.0, b.1 + along.1));
        self.solid(atlas, [(a.0 + side.0, a.1 + side.1), (b.0 + side.0, b.1 + side.1), (b.0 - side.0, b.1 - side.1), (a.0 - side.0, a.1 - side.1)]);
    }

    /// The ellipse of `radii` around `center` over `arc` (degrees from the top, all of it for `None`): filled from the
    /// center, or a ring `stroke` wide inside it.
    fn ellipse(&mut self, atlas: &Atlas, center: Point, radii: Point, stroke: Option<f64>, arc: Option<(f64, f64)>) {
        let largest = radii.0.max(radii.1);
        if largest <= 0.0 || !self.visible(&[(center.0 - radii.0, center.1 - radii.1), (center.0 + radii.0, center.1 + radii.1)]) {
            return;
        }
        let (start, sweep) = arc.map_or((0.0, std::f64::consts::TAU), |(start, sweep)| (start.to_radians(), sweep.to_radians()));
        // An arc of a segment leaves its chord by less than a quarter pixel.
        let whole = ((std::f64::consts::PI * (2.0 * largest).sqrt()).ceil() as usize).clamp(12, 720);
        // A multiple of four puts a corner at each end of the radii.
        let segments = ((whole as f64 * sweep / std::f64::consts::TAU).ceil() as usize).max(4).next_multiple_of(4);
        let on = |radii: Point, index: usize| {
            let angle = start + sweep * index as f64 / segments as f64;
            (center.0 + radii.0 * angle.sin(), center.1 - radii.1 * angle.cos())
        };
        match stroke.filter(|stroke| *stroke < radii.0.min(radii.1)) {
            Some(stroke) => {
                let inner = (radii.0 - stroke, radii.1 - stroke);
                for index in 0..segments {
                    self.solid(atlas, [on(radii, index), on(radii, index + 1), on(inner, index + 1), on(inner, index)]);
                }
            }
            None => {
                for index in (0..segments).step_by(2) {
                    self.solid(atlas, [center, on(radii, index), on(radii, index + 1), on(radii, index + 2)]);
                }
            }
        }
    }

    fn figure(&mut self, atlas: &Atlas, owner: usize, figure: &Figure, style: &Style) {
        let area = figure.area();
        self.rgba = style.rgba;
        self.fade = style.fade.zip(area).map(|(rgba, area)| {
            let ramp = ramp(area.map(|edge| edge as f32), style.angle).map(f64::from);
            Fade { from: (ramp[0], ramp[1]), to: (ramp[2], ramp[3]), rgba }
        });
        self.turn = figure.turn().filter(|turn| *turn != 0.0).zip(area).map(|(turn, area)| {
            let (sin, cos) = turn.to_radians().sin_cos();
            Turn { center: ((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0), sin, cos }
        });
        match *figure {
            Figure::Rect { from, to, stroke: None, .. } => self.fill(atlas, from, to),
            Figure::Rect { from, to, stroke: Some(stroke), .. } => self.frame(atlas, from, to, stroke),
            Figure::Triangle { corners: [a, b, c], stroke: None } => self.solid(atlas, [a, b, c, c]),
            Figure::Triangle { corners, stroke: Some(stroke) } => {
                for (from, to) in [(0, 1), (1, 2), (2, 0)] {
                    self.line(atlas, corners[from], corners[to], stroke);
                }
            }
            Figure::Ellipse { center, radii, stroke, arc, .. } => self.ellipse(atlas, center, radii, stroke, arc),
            Figure::Line { from, to, stroke } => self.line(atlas, from, to, stroke),
            Figure::Image { key, source, from, to, slice, .. } => {
                if let Some(place) = atlas.place(owner, key) {
                    self.sliced(atlas, &place, source, from, to, slice);
                }
            }
            Figure::Clip(_) | Figure::Opacity(_) => {}
        }
        self.fade = None;
        self.turn = None;
    }

    /// The `source` rectangle of the placed image (all of it for `None`) from `a` to `b`, its edges kept `slice` image
    /// pixels wide at the given width in the list's pixels.
    fn sliced(&mut self, atlas: &Atlas, place: &Place, source: Option<[f64; 4]>, a: Point, b: Point, slice: Option<(f64, f64)>) {
        let [left, top, right, bottom] = source.unwrap_or([0.0, 0.0, place.width as f64, place.height as f64]);
        let Some((texels, size)) = slice else {
            return self.sprite(atlas, place, [left, top, right, bottom], a, b);
        };
        let cuts = |from: f64, to: f64, band: f64| {
            let band = band.min((to - from).abs() / 2.0).copysign(to - from);
            [from, from + band, to - band, to]
        };
        let (xs, ys) = (cuts(a.0, b.0, size), cuts(a.1, b.1, size));
        let (us, vs) = (cuts(left, right, texels), cuts(top, bottom, texels));
        for row in 0..3 {
            for column in 0..3 {
                if xs[column] != xs[column + 1] && ys[row] != ys[row + 1] {
                    let source = [us[column], vs[row], us[column + 1], vs[row + 1]];
                    self.sprite(atlas, place, source, (xs[column], ys[row]), (xs[column + 1], ys[row + 1]));
                }
            }
        }
    }

    /// The `source` rectangle of the placed image from `a` to `b`.
    fn sprite(&mut self, atlas: &Atlas, place: &Place, [left, top, right, bottom]: [f64; 4], a: Point, b: Point) {
        let Some((width, height)) = atlas.page_size(place.page) else {
            return;
        };
        let u = |offset: f64| ((place.left as f64 + offset.clamp(0.0, place.width as f64)) / width as f64) as f32;
        let v = |offset: f64| ((place.top as f64 + offset.clamp(0.0, place.height as f64)) / height as f64) as f32;
        let (u0, u1, v0, v1) = (u(left), u(right), v(top), v(bottom));
        self.quad(Ink::Atlas { page: place.page }, [(a, (u0, v0)), ((b.0, a.1), (u1, v0)), (b, (u1, v1)), ((a.0, b.1), (u0, v1))]);
    }

    fn shape_text(&mut self, list: &DrawList, shape: &DrawShape, live: &Live, colors: &Colors, glyphs: &mut impl Glyphs) {
        let (Some((origin, _)), Some(text)) = (self.space.origin(shape, live), list.text_of(shape)) else { return };
        let pen = colors.pen(live.look.ink.unwrap_or(shape.color));
        let opacity = self.opacity;
        self.opacity *= live.look.alpha;
        self.text(usize::from(shape.text_size), origin, text, colors, pen, glyphs);
        self.opacity = opacity;
    }

    /// A text shape in a font of its session's as quads of the glyph pages, each glyph at its pixels of the window: its
    /// shadow, its outline, then its glyphs; nothing until all of its glyphs that may show are rasterized.
    fn font_text(&mut self, list: &DrawList, shape: &DrawShape, live: &Live, colors: &Colors, letters: &mut LetterPages, texts: &mut Texts) {
        let (Some(spec), Some(text)) = (font::spec(list.owner, shape.font), list.text_of(shape)) else { return };
        let layout = texts.get(&spec, text, colors.pen(shape.color), Flow::of(shape));
        let scale = self.space.to_window();
        let Some((anchor, extra_turn)) = self.space.origin(shape, live) else { return };
        let rotation = shape.rotation + extra_turn as f32;
        let look = Decor::of(shape, colors, [scale.0 as f32, scale.1 as f32]);
        let origin = [(anchor.0 * scale.0) as f32, (anchor.1 * scale.1) as f32];
        let size = self.space.size();
        let window = |x: f64, y: f64| [(x * scale.0) as f32, (y * scale.1) as f32];
        let mut area = [0.0, 0.0, (size.0 * scale.0) as f32, (size.1 * scale.1) as f32];
        if let Some(clip) = self.clip {
            let ([left, top], [right, bottom]) = (window(clip[0], clip[1]), window(clip[2], clip[3]));
            area = [area[0].max(left), area[1].max(top), area[2].min(right), area[3].min(bottom)];
        }
        let Some(quads) = letters.quads(&layout, origin, &look, rotation.to_radians(), area) else { return };
        self.turn = (rotation != 0.0).then(|| {
            let (sin, cos) = f64::from(rotation).to_radians().sin_cos();
            Turn { center: anchor, sin, cos }
        });
        self.fade = None;
        let at = |x: f32, y: f32| (f64::from(x) / scale.0, f64::from(y) / scale.1);
        let opacity = self.opacity;
        self.opacity *= live.look.alpha;
        let first = colors.pen(shape.color);
        let ink = |pen: Pen| match live.look.ink {
            Some(ink) if pen == first => colors.glyph(colors.pen(ink), 1),
            _ => colors.glyph(pen, 1),
        };
        for quad in quads.iter() {
            self.rgba = quad.rgba.unwrap_or_else(|| layout.pens.get(usize::from(quad.pen)).map_or(0, |pen| ink(*pen)));
            let ([left, top, right, bottom], [u0, v0, u1, v1]) = (quad.rect, quad.uv);
            let corners = [(at(left, top), (u0, v0)), (at(right, top), (u1, v0)), (at(right, bottom), (u1, v1)), (at(left, bottom), (u0, v1))];
            self.quad(Ink::Letters { page: quad.page }, corners);
        }
        self.turn = None;
        self.opacity = opacity;
    }

    fn text(&mut self, font: usize, origin: Point, text: &[u8], colors: &Colors, pen: Pen, glyphs: &mut impl Glyphs) {
        if font > 3 {
            return;
        }
        let text = String::from_utf8_lossy(text);
        let unit = self.space.unit();
        let line_height = f64::from(glyphs.line_height(font)) * unit.1;
        let advance = |glyph: &Glyph| f64::from(glyph.advance) * unit.0;
        let tab = tab_width(font, unit.0, glyphs);
        let width = self.space.size().0;
        let mut color = pen;
        let mut previous = color;
        let (mut pen_x, mut pen_y) = origin;
        for character in text.chars() {
            let code = character as u32;
            match code {
                text_code::PREVIOUS => color = previous,
                text_code::TAB => pen_x += tab,
                text_code::NEWLINE => {
                    pen_x = origin.0;
                    pen_y += line_height;
                }
                text_code::INVISIBLE | text_code::INVISIBLE2 => color = Pen::of_code(code),
                text_code::ALIGN_RIGHT => pen_x += width - text_width(&text, font, tab, unit.0, glyphs) - origin.0,
                text_code::ALIGN_CENTER => {
                    pen_x += (width - text_width(&text, font, tab, unit.0, glyphs)) / 2.0 - origin.0;
                }
                code if text_code::is_color(code) => {
                    previous = color;
                    color = Pen::of_code(code);
                }
                0..=31 => {}
                _ => {
                    let Some(glyph) = glyphs.glyph(font, character) else {
                        continue;
                    };
                    self.rgba = colors.glyph(color, 1);
                    self.glyph(font, &glyph, (pen_x, pen_y), glyphs);
                    pen_x += advance(&glyph);
                }
            }
        }
    }

    fn glyph(&mut self, font: usize, glyph: &Glyph, pen: Point, glyphs: &mut impl Glyphs) {
        let (atlas, scale, unit) = (glyphs.atlas_size(), f64::from(glyphs.pixel_scale(font)), self.space.unit());
        let (w, h) = (f64::from(glyph.size[0]) / scale * unit.0, f64::from(glyph.size[1]) / scale * unit.1);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let x0 = pen.0 + f64::from(glyph.bearing[0]) * unit.0;
        let y0 = pen.1 + f64::from(glyph.bearing[1]) * unit.1;
        let (x1, y1) = (x0 + w, y0 + h);
        let (u0, v0) = (glyph.atlas[0] / atlas, glyph.atlas[1] / atlas);
        let (u1, v1) = ((glyph.atlas[0] + glyph.size[0]) / atlas, (glyph.atlas[1] + glyph.size[1]) / atlas);
        self.quad(Ink::Glyphs { font, page: glyph.page }, [((x0, y0), (u0, v0)), ((x1, y0), (u1, v0)), ((x1, y1), (u1, v1)), ((x0, y1), (u0, v1))]);
    }
}

/// A tab is four spaces wide, as in the bitmap fonts (twice their widest glyph, a space half of it).
const TAB_SPACES: f64 = 4.0;

fn tab_width(font: usize, unit: f64, glyphs: &mut impl Glyphs) -> f64 {
    glyphs.glyph(font, ' ').map_or(0.0, |glyph| f64::from(glyph.advance) * unit) * TAB_SPACES
}

/// The width of the widest line and the height of all lines of `text` in `font`, in the pixels `Builder::text` draws it in
/// at `unit` pixels to a game pixel; the codes that only color or align take no width.
fn text_extent(text: &str, font: usize, unit: Point, glyphs: &mut impl Glyphs) -> Point {
    let tab = tab_width(font, unit.0, glyphs);
    let widest = text.split('\n').map(|line| text_width(line, font, tab, unit.0, glyphs)).fold(0.0, f64::max);
    let lines = text.matches('\n').count() + 1;
    (widest, lines as f64 * f64::from(glyphs.line_height(font)) * unit.1)
}

/// What `text` takes in a list: in the bitmap font `bitmap` when the list is drawn into the canvas with one, else in the
/// TrueType font at `unit` pixels to a game pixel.
fn measure(text: &[u8], font: usize, unit: Point, bitmap: Option<&Font>, glyphs: &mut impl Glyphs) -> Point {
    let Some(bitmap) = bitmap else {
        return text_extent(&String::from_utf8_lossy(text), font, unit, glyphs);
    };
    let glyphs = RefCell::new(glyphs);
    let wide = |font: usize, character: char| glyphs.borrow_mut().glyph(font, character).map_or(0, |glyph| glyph.advance.round() as i32);
    let (width, height) = bitmap::text_extent(bitmap, font as u8, text, &wide);
    (width as f64, height as f64)
}

/// The advance of the whole text, every line together, as the bitmap fonts align by it; `unit` pixels to a game pixel.
fn text_width(text: &str, font: usize, tab: f64, unit: f64, glyphs: &mut impl Glyphs) -> f64 {
    text.chars()
        .map(|character| match character as u32 {
            text_code::TAB => tab,
            0..=31 => 0.0,
            _ => glyphs.glyph(font, character).map_or(0.0, |glyph| f64::from(glyph.advance) * unit),
        })
        .sum()
}

/// A text shape's outline and shadow in pixels of the window, `scale` of them to a pixel of its list, and their colors
/// as the list's colors.
struct Decor {
    scale: [f32; 2],
    outline: f32,
    outline_rgba: u32,
    shadow: Option<([f32; 2], f32, u32)>,
}

impl Decor {
    fn of(shape: &DrawShape, colors: &Colors, scale: [f32; 2]) -> Self {
        let length = |value: i32| value.max(0) as f32 * scale[1];
        let outline = length(shape.outline);
        let shadow = (shape.shadow_color != 0).then(|| {
            let offset = [shape.shadow_x as f32 * scale[0], shape.shadow_y as f32 * scale[1]];
            (offset, length(shape.shadow_blur) * 0.5, colors.shape(shape.shadow_color))
        });
        Self { scale, outline, outline_rgba: colors.shape(shape.outline_color), shadow }
    }

    fn passes(&self) -> Vec<([f32; 2], Option<Grown>, Option<u32>)> {
        font::passes(self.outline, self.outline_rgba, self.shadow)
    }
}

/// The prim of a text shape in a font of its session's, its colors' alpha multiplied by `opacity`; `None` for a font
/// the session has not set.
fn text_prim(texts: &mut Texts, list: &DrawList, shape: &DrawShape, live: &Live, space: &Space, colors: &Colors, opacity: f64) -> Option<Prim> {
    let (spec, text) = (font::spec(list.owner, shape.font)?, list.text_of(shape)?);
    let first = colors.pen(shape.color);
    let layout = texts.get(&spec, text, first, Flow::of(shape));
    let window = space.to_window();
    let (anchor, extra_turn) = space.origin(shape, live)?;
    let decor = Decor::of(shape, colors, [window.0 as f32, window.1 as f32]);
    let opacity = opacity * live.look.alpha;
    let unit = |rgba: u32| {
        let [red, green, blue, alpha] = rgba.to_le_bytes().map(|channel| f32::from(channel) / 255.0);
        [red, green, blue, alpha * opacity as f32]
    };
    let ink = |pen: Pen| match live.look.ink {
        Some(ink) if pen == first => colors.glyph(colors.pen(ink), 1),
        _ => colors.glyph(pen, 1),
    };
    Some(Prim::Text(TextPrim {
        inks: layout.pens.iter().map(|pen| unit(ink(*pen))).collect(),
        layout,
        origin: [(anchor.0 * window.0) as f32, (anchor.1 * window.1) as f32],
        scale: decor.scale,
        turn: (shape.rotation + extra_turn as f32).to_radians(),
        outline: decor.outline,
        outline_color: unit(decor.outline_rgba),
        shadow: decor.shadow.map(|(offset, sigma, rgba)| Shadow { offset, sigma, color: unit(rgba) }),
    }))
}

/// The layouts of the text shapes in fonts of the sessions, kept while the screen updates after the one that laid
/// them out still draw them.
#[derive(Default)]
struct Texts {
    now: HashMap<u64, Vec<Laid>>,
    before: HashMap<u64, Vec<Laid>>,
}

struct Laid {
    serial: u64,
    pen: Pen,
    flow: Flow,
    text: Vec<u8>,
    layout: Arc<TextLayout>,
}

impl Texts {
    /// Starts a screen update: what the last one did not draw is dropped at the next.
    fn turn(&mut self) {
        self.before = std::mem::take(&mut self.now);
    }

    fn get(&mut self, spec: &FontSpec, text: &[u8], pen: Pen, flow: Flow) -> Arc<TextLayout> {
        let mut hasher = DefaultHasher::new();
        (spec.serial, pen, text).hash(&mut hasher);
        (flow.wrap.to_bits(), flow.max_lines, flow.line_gap.to_bits(), flow.letter_gap.to_bits(), flow.align, flow.valign).hash(&mut hasher);
        let hash = hasher.finish();
        let same = |laid: &Laid| laid.serial == spec.serial && laid.pen == pen && laid.flow == flow && laid.text == text;
        if let Some(laid) = self.now.get(&hash).and_then(|all| all.iter().find(|laid| same(laid))) {
            return Arc::clone(&laid.layout);
        }
        let kept = self.before.get_mut(&hash).and_then(|all| all.iter().position(same).map(|at| all.swap_remove(at)));
        let laid = kept.unwrap_or_else(|| Laid {
            serial: spec.serial,
            pen,
            flow,
            text: text.to_vec(),
            layout: Arc::new(font::layout(spec, text, pen, flow)),
        });
        let layout = Arc::clone(&laid.layout);
        self.now.entry(hash).or_default().push(laid);
        layout
    }
}

/// The side of a glyph page of the renderer's textures.
const LETTER_PAGE: usize = 1024;
const LETTER_PAGES: usize = 4;

/// Glyph bitmaps as white pixels of alpha for the renderer, in pages packed in rows, each bitmap once for each way a
/// text draws it, and the quads of each text drawn last, kept while the screen updates draw it unchanged. Full pages
/// are emptied once a screen update, which then is drawn again.
#[derive(Default)]
struct LetterPages {
    pages: Vec<(AtlasPage, Shelves)>,
    placed: HashMap<(GlyphKey, [u32; 3]), Place>,
    emptied: bool,
    again: bool,
    now: HashMap<LetterRun, (Arc<TextLayout>, Arc<[LetterQuad]>)>,
    before: HashMap<LetterRun, (Arc<TextLayout>, Arc<[LetterQuad]>)>,
}

/// A text as the glyph pages draw it: its layout, from where and at what scale, turned how far, inside which pixels of
/// the window, and its outline and shadow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LetterRun {
    layout: usize,
    at: [u32; 4],
    turn: u32,
    area: [u32; 4],
    outline: [u32; 2],
    shadow: Option<[u32; 4]>,
}

/// A glyph quad from page `page`: its pixels of the window before the text turns, its texels, and its color, `None`
/// for its glyph's pen.
#[derive(Clone, Copy, Debug)]
struct LetterQuad {
    page: usize,
    rect: [f32; 4],
    uv: [f32; 4],
    rgba: Option<u32>,
    pen: u16,
}

impl LetterPages {
    /// Starts a screen update: a text the last one did not draw is dropped at the next.
    fn turn(&mut self) {
        self.before = std::mem::take(&mut self.now);
        self.emptied = false;
    }

    /// The quads of `layout` drawn from `origin` as `decor` says, turned by `turn` around `origin`, of the glyphs that
    /// may show in `area`; `None` while one of them is not rasterized, which is asked for.
    fn quads(&mut self, layout: &Arc<TextLayout>, origin: [f32; 2], decor: &Decor, turn: f32, area: [f32; 4]) -> Option<Arc<[LetterQuad]>> {
        let run = LetterRun {
            layout: Arc::as_ptr(layout) as usize,
            at: [origin[0], origin[1], decor.scale[0], decor.scale[1]].map(f32::to_bits),
            turn: turn.to_bits(),
            area: area.map(f32::to_bits),
            outline: [decor.outline.to_bits(), decor.outline_rgba],
            shadow: decor.shadow.map(|([x, y], sigma, rgba)| [x.to_bits(), y.to_bits(), sigma.to_bits(), rgba]),
        };
        if let Some((_, quads)) = self.now.get(&run) {
            return Some(Arc::clone(quads));
        }
        if let Some(kept) = self.before.remove(&run) {
            let quads = Arc::clone(&kept.1);
            self.now.insert(run, kept);
            return Some(quads);
        }
        let (sin, cos) = turn.sin_cos();
        let emptied = self.emptied;
        let mut quads = Vec::new();
        let mut missing = false;
        for (offset, grown, rgba) in decor.passes() {
            let start = [origin[0] + offset[0], origin[1] + offset[1]];
            for (placed, em, at) in font::glyph_points(layout, start, decor.scale) {
                let raster = font::raster(em, grown);
                let reach = font::glyph_reach(em, &raster, at);
                let reach = if turn == 0.0 { reach } else { font::turned_about(reach, origin, sin, cos) };
                if reach[0] >= area[2] || reach[1] >= area[3] || reach[2] <= area[0] || reach[3] <= area[1] {
                    continue;
                }
                let (key, point) = font::glyph_key(placed, &raster, at);
                let Some(bitmap) = font::ready(key) else {
                    font::want(key);
                    missing = true;
                    continue;
                };
                if missing || bitmap.width == 0 {
                    continue;
                }
                let Some(place) = self.place(key, &raster, &bitmap) else { continue };
                let page = LETTER_PAGE as f32;
                let uv = [place.left, place.top, place.left + place.width, place.top + place.height].map(|texel| texel as f32 / page);
                quads.push(LetterQuad { page: place.page, rect: font::glyph_rect(&bitmap, &raster, point), uv, rgba, pen: placed.pen });
            }
        }
        if missing {
            return None;
        }
        let quads: Arc<[LetterQuad]> = quads.into();
        if self.emptied == emptied {
            self.now.insert(run, (Arc::clone(layout), Arc::clone(&quads)));
        }
        Some(quads)
    }

    fn place(&mut self, key: GlyphKey, raster: &font::Raster, bitmap: &GlyphBitmap) -> Option<Place> {
        let look = raster.grown.map_or([u32::MAX; 2], |grown| [grown.width.to_bits(), grown.sigma.to_bits()]);
        let look = [look[0], look[1], raster.magnify.to_bits()];
        if let Some(place) = self.placed.get(&(key, look)) {
            return Some(*place);
        }
        let (width, height) = (bitmap.width, bitmap.height);
        if width > LETTER_PAGE || height > LETTER_PAGE {
            return None;
        }
        let free = |pages: &mut Vec<(AtlasPage, Shelves)>| {
            pages.iter_mut().enumerate().find_map(|(page, (_, shelves))| shelves.place(width as u32, height as u32).map(|at| (page, at)))
        };
        let (page, at) = match free(&mut self.pages) {
            Some(found) => found,
            None if self.pages.len() < LETTER_PAGES => {
                let mut canvas = Canvas::new(0, 0);
                if !canvas.try_resize(LETTER_PAGE, LETTER_PAGE) {
                    return None;
                }
                let full = Rect { left: 0, top: 0, right: LETTER_PAGE as i32, bottom: LETTER_PAGE as i32 };
                let page = AtlasPage { canvas, pending: Some(full), nearest: false };
                self.pages.push((page, Shelves::new(LETTER_PAGE as u32, LETTER_PAGE as u32)));
                free(&mut self.pages)?
            }
            None if !self.emptied => {
                self.pages.iter_mut().for_each(|(_, shelves)| shelves.clear());
                self.placed.clear();
                self.now.clear();
                self.before.clear();
                (self.emptied, self.again) = (true, true);
                free(&mut self.pages)?
            }
            None => return None,
        };
        let alpha = |at: usize| (font::cover(bitmap, raster, at).clamp(0.0, 1.0) * 255.0).round() as u8;
        let pixels: Vec<u8> = (0..width * height).flat_map(|at| [255, 255, 255, alpha(at)]).collect();
        let place = Place { page, left: at[0] as usize, top: at[1] as usize, width, height };
        let (atlas_page, _) = &mut self.pages[page];
        atlas_page.canvas.copy(place.left, place.top, width, &pixels);
        let rect = Rect { left: place.left as i32, top: place.top as i32, right: (place.left + width) as i32, bottom: (place.top + height) as i32 };
        atlas_page.pending = union(atlas_page.pending, Some(rect));
        self.placed.insert((key, look), place);
        Some(place)
    }
}
/// The side of a page the images are packed into; a wider or taller image takes a page of its own size.
const ATLAS_PAGE: usize = 2048;
/// The opaque white block at the first page's corner, which the plain shapes draw from its middle.
const ATLAS_WHITE: usize = 4;
const ATLAS_GRID: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    page: usize,
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

/// The pixels of one atlas texture, straight alpha, the part of them not yet in the texture, and whether the texture
/// takes the nearest pixel.
struct AtlasPage {
    canvas: Canvas,
    pending: Option<Rect>,
    nearest: bool,
}

/// Every session's images packed into pages, a transparent pixel apart, the `NEAREST` ones on pages of their own, as the
/// game's textures sample one way each. The first page also holds the white block.
#[derive(Default)]
struct Atlas {
    version: Option<u64>,
    pages: Vec<AtlasPage>,
    placed: Vec<((usize, ImageKey), Place, Arc<Image>)>,
}

impl Atlas {
    fn place(&self, owner: usize, key: ImageKey) -> Option<Place> {
        self.placed.iter().find(|(known, _, _)| *known == (owner, key)).map(|(_, place, _)| *place)
    }

    fn page_size(&self, page: usize) -> Option<(usize, usize)> {
        self.pages.get(page).map(|page| (page.canvas.width(), page.canvas.height()))
    }

    fn white(&self) -> Option<(f32, f32)> {
        let middle = ATLAS_WHITE as f32 / 2.0;
        self.page_size(0).map(|(width, height)| (middle / width as f32, middle / height as f32))
    }

    /// Follows `images`: images that kept their place and size are written in place, any other change packs all anew.
    fn follow(&mut self, images: &Images) {
        if self.version == Some(images.version) {
            return;
        }
        self.version = Some(images.version);
        let kept = self.placed.len() == images.entries.len()
            && self.placed.iter().zip(&images.entries).all(|((key, place, old), (new_key, image))| {
                key == new_key && (place.width, place.height) == (image.width, image.height) && old.look == image.look
            });
        if kept && !self.pages.is_empty() {
            for ((_, place, image), (_, new_image)) in self.placed.iter_mut().zip(&images.entries) {
                if !Arc::ptr_eq(image, new_image) {
                    *image = Arc::clone(new_image);
                    write(&mut self.pages[place.page], place, image);
                }
            }
            return;
        }
        self.pack(images);
    }

    fn pack(&mut self, images: &Images) {
        let mut order: Vec<usize> = (0..images.entries.len()).collect();
        order.sort_by_key(|&index| (images.entries[index].1.look.nearest, std::cmp::Reverse(images.entries[index].1.height)));
        // (width, height, nearest) of each page in use, and the shelf being filled on the last packed page.
        let mut sizes = vec![(ATLAS_WHITE, ATLAS_WHITE, false)];
        let (mut shelf_page, mut x, mut y, mut shelf_height) = (0, ATLAS_WHITE + 1, 0, ATLAS_WHITE);
        let mut places = vec![None; images.entries.len()];
        for index in order {
            let image = &images.entries[index].1;
            let (width, height, nearest) = (image.width, image.height, image.look.nearest);
            if width > ATLAS_PAGE || height > ATLAS_PAGE {
                sizes.push((width, height, nearest));
                places[index] = Some(Place { page: sizes.len() - 1, left: 0, top: 0, width, height });
                continue;
            }
            if x + width > ATLAS_PAGE {
                (x, y) = (0, y + shelf_height + 1);
                shelf_height = 0;
            }
            if y + height > ATLAS_PAGE || sizes[shelf_page].2 != nearest {
                sizes.push((0, 0, nearest));
                (shelf_page, x, y, shelf_height) = (sizes.len() - 1, 0, 0, 0);
            }
            places[index] = Some(Place { page: shelf_page, left: x, top: y, width, height });
            let size = &mut sizes[shelf_page];
            *size = (size.0.max(x + width), size.1.max(y + height), nearest);
            x += width + 1;
            shelf_height = shelf_height.max(height);
        }
        self.pages.truncate(sizes.len());
        // A page the memory cannot hold stays empty, and its images are not drawn.
        let mut made = Vec::with_capacity(sizes.len());
        for (index, (width, height, nearest)) in sizes.into_iter().enumerate() {
            let size = (width.next_multiple_of(ATLAS_GRID), height.next_multiple_of(ATLAS_GRID));
            if index == self.pages.len() {
                self.pages.push(AtlasPage { canvas: Canvas::new(0, 0), pending: None, nearest });
            }
            let page = &mut self.pages[index];
            page.nearest = nearest;
            let fits = page.canvas.try_resize(size.0, size.1);
            page.pending = fits.then_some(Rect { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 });
            made.push(fits);
        }
        self.placed.clear();
        if !made[0] {
            self.pages.clear();
            return;
        }
        let white = Place { page: 0, left: 0, top: 0, width: ATLAS_WHITE, height: ATLAS_WHITE };
        self.pages[0].canvas.copy(white.left, white.top, white.width, &[0xff; ATLAS_WHITE * ATLAS_WHITE * 4]);
        for ((key, image), place) in images.entries.iter().zip(places) {
            let Some(place) = place.filter(|place| made[place.page]) else {
                continue;
            };
            self.pages[place.page].canvas.copy(place.left, place.top, place.width, &straight(image));
            self.placed.push((*key, place, Arc::clone(image)));
        }
    }
}

/// An image's pixels with straight alpha, as the game's renderer blends them. A premultiplied pixel brighter than its
/// alpha allows, which only premultiplied colors hold, comes out clamped.
fn straight(image: &Image) -> std::borrow::Cow<'_, [u8]> {
    if !image.look.premultiplied {
        return std::borrow::Cow::Borrowed(image.pixels());
    }
    let unmultiply =
        |channel: u8, alpha: u8| if alpha == 0 { 0 } else { ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8 };
    std::borrow::Cow::Owned(
        image.pixels().chunks_exact(4).flat_map(|pixel| [0, 1, 2].map(|at| unmultiply(pixel[at], pixel[3])).into_iter().chain([pixel[3]])).collect(),
    )
}

fn write(page: &mut AtlasPage, place: &Place, image: &Image) {
    page.canvas.copy(place.left, place.top, place.width, &straight(image));
    let rect =
        Rect { left: place.left as i32, top: place.top as i32, right: (place.left + place.width) as i32, bottom: (place.top + place.height) as i32 };
    page.pending = union(page.pending, Some(rect));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scene {
    generation: u64,
    width: usize,
    height: usize,
    target_height: u32,
    map: Option<((i32, i32), u32)>,
    mouse: Option<(i32, i32)>,
    fonts: bool,
    /// Changes at every update that moves a shape drawn into the canvas.
    motion: u64,
}

struct Drawn {
    scene: Scene,
    used: [u64; 4],
    palette: Palette,
}

/// The lists drawn into one canvas and the quads that show it, above it the shapes the renderer draws and above those
/// the TrueType glyphs. While `layered` the renderer's shapes become `prims` the game's device composes into sheets,
/// each relative to its item's origin, else quads of the atlas. The prims of a shape are kept while it shows the same
/// relative to what it is placed on; the sheets keep the groups that did not change.
#[derive(Default)]
struct Picture {
    canvas: Option<Canvas>,
    layers: Vec<(Arc<DrawList>, Vec<WideGlyph>)>,
    missing: Vec<(usize, char)>,
    bitmap_fonts: bool,
    mesh: Mesh,
    drawn: Option<Drawn>,
    pending: Option<Rect>,
    atlas: Atlas,
    layered: bool,
    prims: Vec<Prim>,
    items: Vec<Item>,
    pieces: HashMap<usize, Vec<Option<Piece>>>,
    sheets: Sheets,
    /// What each sheet composes again at this update.
    work: Vec<Work>,
    /// The sheets whose game textures hold what they showed at the last update.
    known: Vec<bool>,
    /// Every group is composed again: the images they draw changed.
    everything: bool,
    /// The sheets could not hold the groups, so the renderer's shapes became quads of the atlas.
    overflowed: bool,
    /// The images of other processes, which may change at any time.
    shared: Vec<gpu::ImageKey>,
    image_changes: Option<u64>,
    /// The generation of the lists the sheets could not take, which the atlas draws.
    fallback: Option<u64>,
    motion: Motion,
    shown_pixels: Vec<(usize, u64)>,
    canvas_motion: u64,
    /// What the last composed prims were made from.
    inputs: Option<Inputs>,
    sent: Sent,
    texts: Texts,
    letters: LetterPages,
}

/// What the renderer's shapes of a screen update are made from: the lists, each by its serial and whether a shape of
/// it moves, the screen, the palette and the sheets whose textures hold what they showed.
#[derive(PartialEq)]
struct Inputs {
    lists: Vec<(u64, bool)>,
    view: View,
    palette: Palette,
    known: Vec<bool>,
    fonts: u64,
}

/// The prims of a shape relative to what it is placed on, what they were made from (the list by its serial, the
/// record, the list's pixels and text colors and a text's bytes), their bounds and a number that changes whenever they
/// do.
struct Piece {
    serial: u64,
    check: Check,
    prims: Vec<Prim>,
    bounds: Vec<Option<[f32; 4]>>,
    version: u64,
    record: DrawShape,
    pixels: u64,
    text_colors: [u32; TEXT_COLORS],
    bytes: Vec<u8>,
}

/// What a shape's prims depend on besides its record.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Check {
    reference: Reference,
    window: [u64; 2],
    unit: [u64; 2],
    span: [u64; 2],
    turn: u64,
    opacity: u64,
    zoom: u32,
    font: u64,
    palette: u64,
}

impl Reference {
    /// The reference of `shape`, on `anchor` when it is on a target, and where it lies in its list's pixels.
    fn of(shape: &DrawShape, anchor: Option<&anchor::Anchor>, space: &Space) -> (Self, Point) {
        if let Some(anchor) = anchor {
            let name = match shape.target {
                target::CONTROL => {
                    let mut name = DefaultHasher::new();
                    anchor::screen_name(shape, space.text).to_lowercase().hash(&mut name);
                    name.finish()
                }
                _ => 0,
            };
            let at = [shape.target_x.to_bits(), shape.target_y.to_bits()];
            let reference = Self::Target { kind: shape.target, unit_box: shape.target_box, edge: shape.target_edge, id: shape.target_id, name, at };
            return (reference, (anchor.at[0], anchor.at[1]));
        }
        match shape.coordinates {
            coordinates::MAP | coordinates::MAP_ANCHOR => (Self::Map, space.point(&DrawShape { coordinates: coordinates::MAP, ..*shape }, 0.0, 0.0)),
            coordinates::MOUSE => (Self::Mouse, space.point(shape, 0.0, 0.0)),
            _ => (Self::Screen, (0.0, 0.0)),
        }
    }
}

impl Picture {
    fn shows(&self, scene: &Scene, palette: &Palette) -> bool {
        self.drawn.as_ref().is_some_and(|drawn| {
            let unused = |index: usize| drawn.used[index >> 6] >> (index & 63) & 1 == 0;
            drawn.scene == *scene && (0..palette.len()).all(|index| unused(index) || drawn.palette[index] == palette[index])
        })
    }

    fn blank(&self) -> bool {
        let inked = self.canvas.as_ref().is_some_and(|canvas| canvas.dirty().is_some());
        let text = |list: &DrawList| list.shapes.iter().any(|shape| shape.kind == shape_kind::TEXT);
        let quads = |list: &DrawList| list.shapes.iter().any(|shape| list.quad(shape));
        self.drawn.is_some()
            && !inked
            && self.missing.is_empty()
            && self.layers.iter().all(|(list, wide)| wide.is_empty() && !quads(list) && (self.bitmap_fonts || !text(list)))
    }

    /// Whether a character laid out without its width has one now, so the lines after it move.
    fn arrived(&self, glyphs: &mut impl Glyphs) -> bool {
        self.missing.iter().any(|&(font, character)| glyphs.glyph(font, character).is_some())
    }

    fn draw(&mut self, scene: Scene, view: &View, game: GameColors, fonts: Option<&[Font; 4]>, lists: &[Arc<DrawList>], glyphs: &mut impl Glyphs) {
        let canvas = self.canvas.get_or_insert_with(|| Canvas::new(0, 0));
        if (canvas.width(), canvas.height()) != (scene.width, scene.height) {
            canvas.resize(scene.width, scene.height);
            self.pending = Some(Rect { left: 0, top: 0, right: scene.width as i32, bottom: scene.height as i32 });
        }
        let cleared = canvas.clear();
        let used = Cell::new([0; 4]);
        let glyphs = RefCell::new(glyphs);
        self.layers.clear();
        self.bitmap_fonts = fonts.is_some();
        let missing = RefCell::new(std::mem::take(&mut self.missing));
        missing.borrow_mut().clear();
        let wide_advance = |font: usize, character: char| match glyphs.borrow_mut().glyph(font, character) {
            Some(glyph) => glyph.advance.round() as i32,
            None => {
                let mut missing = missing.borrow_mut();
                if !missing.contains(&(font, character)) {
                    missing.push((font, character));
                }
                0
            }
        };
        for list in lists {
            let mut wide = Vec::new();
            if !list.sharp {
                let renderer = Renderer {
                    colors: Colors::new(list, game, &used),
                    pixels: &list.pixels,
                    fonts: fonts.map_or([None; 4], |fonts| fonts.each_ref().map(Some)),
                    view: view.place,
                    wide_advance: &wide_advance,
                };
                renderer.draw(canvas, &list.canvas_shapes(), &list.text, &mut wide);
            }
            self.layers.push((Arc::clone(list), wide));
        }
        let glyphs = glyphs.into_inner();
        self.missing = missing.into_inner();
        self.pending = union(self.pending, union(cleared, canvas.dirty()));
        self.drawn = Some(Drawn { scene, used: used.get(), palette: *game.palette });
        self.compose(view, game, glyphs);
    }

    /// Builds the mesh and the prims anew; once more when the glyph pages were emptied on the way, and as quads of the
    /// atlas when the sheets cannot hold the groups.
    fn compose(&mut self, view: &View, game: GameColors, glyphs: &mut impl Glyphs) {
        let inputs = Inputs {
            lists: self.layers.iter().map(|(list, _)| (list.serial, list.live.iter().any(|live| live.moving))).collect(),
            view: view.clone(),
            palette: *game.palette,
            known: self.known.clone(),
            fonts: font::changes(),
        };
        let same = self.layered && !self.everything && self.shared.is_empty() && !self.sheets.pending() && !self.overflowed;
        if same && self.inputs.as_ref() == Some(&inputs) && !inputs.lists.iter().any(|(_, moving)| *moving) {
            for (sheet, work) in self.work.iter_mut().enumerate() {
                if !self.sheets.glassy(sheet) {
                    *work = Work::default();
                }
            }
            return;
        }
        self.inputs = Some(inputs);
        self.texts.turn();
        self.letters.turn();
        self.overflowed = false;
        for _ in 0..3 {
            self.letters.again = false;
            self.compose_once(view, game, glyphs);
            if self.overflowed && self.layered {
                self.layered = false;
                continue;
            }
            if !self.letters.again {
                break;
            }
        }
    }

    fn compose_once(&mut self, view: &View, game: GameColors, glyphs: &mut impl Glyphs) {
        self.mesh.clear();
        self.prims.clear();
        self.items.clear();
        self.work.clear();
        if self.canvas.as_ref().is_some_and(|canvas| canvas.dirty().is_some()) {
            self.mesh.canvas();
        }
        let used = Cell::new([0; 4]);
        if self.layered {
            self.pieces.retain(|owner, _| self.layers.iter().any(|(list, _)| list.owner == *owner));
        }
        for (list, _) in &self.layers {
            let colors = Colors::new(list, game, &used);
            if self.layered {
                let pieces = self.pieces.entry(list.owner).or_default();
                let mut out = Out { prims: &mut self.prims, items: &mut self.items, texts: &mut self.texts, shared: &self.shared };
                out.list(list, view, &colors, game.palette, pieces);
            } else {
                self.mesh.quads(list, view, &colors, &self.atlas, &mut self.letters, &mut self.texts);
            }
        }
        if !self.prims.is_empty() {
            let size = [view.window.0 as u32, view.window.1 as u32];
            match self.sheets.arrange(&self.prims, &self.items, size, &self.known, self.everything) {
                Ok((parts, work)) => {
                    for part in &parts {
                        self.mesh.layer(part);
                    }
                    self.work = work;
                }
                Err(Overflow) => self.overflowed = true,
            }
        }
        for (list, wide) in &self.layers {
            let colors = Colors::new(list, game, &used);
            let space = Space { view, sharp: false, text: &[], pixels: 0 };
            for glyph in wide {
                let font = usize::from(glyph.font);
                let Some(game_glyph) = glyphs.glyph(font, glyph.character) else {
                    continue;
                };
                let pen = (f64::from(glyph.x), f64::from(glyph.y));
                let mut builder = Builder::new(&mut self.mesh, &space);
                builder.rgba = colors.glyph(glyph.pen, 1);
                builder.glyph(font, &game_glyph, pen, glyphs);
            }
            self.mesh.text(list, view, &colors, glyphs, list.sharp || !self.bitmap_fonts);
        }
    }
}

/// Where the prims of a screen update go while they are made, with the layouts of its text and the images of other
/// processes.
struct Out<'a> {
    prims: &'a mut Vec<Prim>,
    items: &'a mut Vec<Item>,
    texts: &'a mut Texts,
    shared: &'a [gpu::ImageKey],
}

impl Out<'_> {
    /// The prims of the shapes of `list` the renderer draws, each relative to what it is placed on, made again only
    /// for a shape that moves or is drawn otherwise than its piece of `pieces` was made.
    fn list(&mut self, list: &DrawList, view: &View, colors: &Colors, palette: &Palette, pieces: &mut Vec<Option<Piece>>) {
        let space = Space::of(view, list);
        let (window, unit) = (space.to_window(), space.unit());
        let palette = match list.palette {
            true => {
                let mut hasher = DefaultHasher::new();
                palette.hash(&mut hasher);
                hasher.finish()
            }
            false => 0,
        };
        pieces.resize_with(list.shapes.len(), || None);
        let (mut opacity, mut fade, mut shift, mut clipped) = (1.0_f64, 1.0_f64, [0.0_f64; 2], false);
        for (index, shape) in list.shapes.iter().enumerate() {
            if !list.quad(shape) {
                continue;
            }
            let mut live = list.live(index);
            if shape.kind == shape_kind::OPACITY {
                (opacity, fade, shift) = (f64::from(shape.color >> 24) / 255.0, live.look.alpha, live.look.offset);
                continue;
            }
            let offset = [live.look.offset[0] + shift[0], live.look.offset[1] + shift[1]];
            let alpha = (live.look.alpha * fade) as f32;
            (live.look.offset, live.look.alpha) = ([0.0; 2], 1.0);
            let anchor = match shape.target {
                target::NONE => None,
                _ => match space.anchor(shape) {
                    Some(anchor) => Some(anchor),
                    None => continue,
                },
            };
            let (reference, origin) = Reference::of(shape, anchor.as_ref(), &space);
            let reference = if live.moving { Reference::Moving(index as u32) } else { reference };
            let base = [(origin.0 * window.0) as f32, (origin.1 * window.1) as f32];
            let origin = [((origin.0 + offset[0]) * window.0) as f32, ((origin.1 + offset[1]) * window.1) as f32];
            let check = Check {
                reference,
                window: [window.0.to_bits(), window.1.to_bits()],
                unit: [unit.0.to_bits(), unit.1.to_bits()],
                span: anchor.map_or([0; 2], |anchor| anchor.span.map(|span| (span * 1024.0).round().to_bits())),
                turn: anchor.map_or(0, |anchor| anchor.turn.to_bits()),
                opacity: opacity.to_bits(),
                zoom: view.place.zoom.to_bits(),
                font: if in_font(shape) { font::spec(list.owner, shape.font).map_or(0, |spec| spec.serial) } else { 0 },
                palette,
            };
            let slot = &mut pieces[index];
            let kept = anchor.is_some_and(|anchor| anchor.kept);
            let bytes = || if shape.kind == shape_kind::TEXT { list.text_of(shape).unwrap_or(&[]) } else { &[] };
            let same = |piece: &Piece| {
                piece.serial == list.serial
                    || (piece.record == *shape
                        && piece.pixels == list.pixels_id
                        && piece.text_colors == list.text_colors
                        && piece.bytes[..] == *bytes())
            };
            let fresh = slot.as_ref().is_some_and(|piece| piece.check == check && same(piece));
            if live.moving || kept || !fresh {
                let mut made = Vec::new();
                if in_font(shape) {
                    made.extend(text_prim(self.texts, list, shape, &live, &space, colors, opacity));
                } else if let Some(figure) = Figure::of(shape, &live, anchor.as_ref(), &space) {
                    let mut style = Style::of(shape, colors);
                    if Depth::of(shape).on_world() {
                        style.backdrop = None;
                    }
                    figure.prims(list.owner, &style, opacity, window, &mut made);
                }
                let made: Vec<Prim> = made.iter().map(|prim| prim.moved([-base[0], -base[1]])).collect();
                let version = match slot {
                    Some(piece) if piece.prims == made => piece.version,
                    _ => next_serial(),
                };
                let bounds = made.iter().map(Prim::bounds).collect();
                let (record, pixels, text_colors, bytes) = (*shape, list.pixels_id, list.text_colors, bytes().to_vec());
                *slot = Some(Piece { serial: list.serial, check, prims: made, bounds, version, record, pixels, text_colors, bytes });
            } else if let Some(piece) = slot.as_mut() {
                piece.serial = list.serial;
            }
            let Some(piece) = slot.as_ref() else { continue };
            let place = (shape.kind != shape_kind::CLIP).then(|| Depth::of(shape));
            if shape.kind == shape_kind::CLIP {
                clipped = matches!(piece.prims.first(), Some(Prim::Clip(Some(_))));
            }
            let glass = piece.prims.iter().any(|prim| matches!(prim, Prim::Backdrop { .. }));
            for (prim, bounds) in piece.prims.iter().zip(&piece.bounds) {
                let live = glass || matches!(prim, Prim::Image { image, .. } if self.shared.contains(image));
                self.prims.push(prim.clone());
                self.items.push(Item {
                    place,
                    reference,
                    origin,
                    alpha,
                    bounds: *bounds,
                    version: piece.version,
                    shape: (list.owner, index as u32),
                    live,
                    glass,
                });
            }
        }
        if clipped {
            self.prims.push(Prim::Clip(None));
            let shape = (list.owner, u32::MAX);
            let item = Item {
                place: None,
                reference: Reference::Screen,
                origin: [0.0; 2],
                alpha: 1.0,
                bounds: None,
                version: 0,
                shape,
                live: false,
                glass: false,
            };
            self.items.push(item);
        }
    }
}

fn union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => {
            Some(Rect { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) })
        }
        (a, b) => a.or(b),
    }
}

mod game {
    use std::panic::{self, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use bwrapi_layout::{render_target, FontLayout, Layout, RenderLayout};
    use bwrapi_memory::{GameThreadReads, InProcessMemory, ProcessMemory, ProcessMemoryExt};

    use super::{
        current_filter, filter_pixels, filter_size, lock, measure, motion, placed, show_pixels, taken_lists, Atlas, Depth, Device, DrawError, Filter,
        Font, FontColors, GameColors, Glyph, Glyphs, Ink, LetterPages, Mesh, Palette, Picture, Scene, Space, Vertex, View, GENERATION, IMAGES,
        PLACED, RENDER_HD, RENDER_SIZE, SHAPES,
    };
    use crate::bitmap::{self, Canvas, Rect};
    use crate::slots::{read_word, write_word, VtableCopy};
    use crate::{gpu, hook};
    use bwrapi_layout::function::Convention;
    use bwrapi_layout::{Entry, Thiscall};

    /// Whether a list holds a shape, or a shape its list left out still goes away.
    fn any() -> bool {
        SHAPES.load(Ordering::Acquire) != 0 || MOVING.load(Ordering::Acquire)
    }

    static MOVING: AtomicBool = AtomicBool::new(false);

    static FONTS: OnceLock<[Font; 4]> = OnceLock::new();

    /// Until the game's bitmap fonts are read, or when they cannot be, text takes the TrueType path.
    pub(crate) fn load_fonts() {
        let read = || -> Option<[Font; 4]> {
            let storage = crate::game_data()?;
            let font = |name: &str| Font::parse(&storage.read(&format!("SD/font/{name}.fnt")).ok()?);
            Some([font("font8")?, font("font10")?, font("font16")?, font("font16x")?])
        };
        if let Some(fonts) = read() {
            let _ = FONTS.set(fonts);
        }
    }

    impl Scene {
        fn now(view: &View, target_height: u32, fonts: bool, motion: u64) -> Self {
            let placed = PLACED.load(Ordering::Acquire);
            Self {
                generation: GENERATION.load(Ordering::Acquire),
                width: view.width as usize,
                height: view.height as usize,
                target_height,
                map: (placed & placed::MAP != 0).then_some((view.place.map, view.place.zoom.to_bits())),
                mouse: (placed & placed::MOUSE != 0).then_some(view.place.mouse),
                fonts,
                motion,
            }
        }
    }

    static COPY: VtableCopy<Thiscall, (usize, usize, u32, u32), usize> = VtableCopy::new();
    static PICTURE: Mutex<Option<Picture>> = Mutex::new(None);
    static TEXTURE: Mutex<Texture> = Mutex::new(Texture::none());
    static FILTER_TEXTURE: Mutex<Texture> = Mutex::new(Texture::none());
    static FILTER_PICTURE: Mutex<Option<FilterPicture>> = Mutex::new(None);
    /// The texture of each atlas page, by page.
    static ATLAS_TEXTURES: Mutex<Vec<Texture>> = Mutex::new(Vec::new());
    /// The texture of each glyph page, by page.
    static LETTER_TEXTURES: Mutex<Vec<Texture>> = Mutex::new(Vec::new());
    /// The game texture of each composed sheet, by sheet.
    static LAYERS: Mutex<Vec<Layer>> = Mutex::new(Vec::new());
    static LENT_SORT: Mutex<LentSort> = Mutex::new(LentSort { buffer: Vec::new(), game: None });

    /// A longer sort list that stands in for the game's while its render runs, when the game's has no room for the
    /// lists' entries. The game grows its own only for its own entries, with an allocator of its own, so its list
    /// is put back as it was once the render returns.
    struct LentSort {
        buffer: Vec<u8>,
        game: Option<GameSort>,
    }

    struct GameSort {
        at: usize,
        width: usize,
        data: usize,
        len: usize,
        capacity: usize,
    }

    impl LentSort {
        /// Makes room for `more` entries of `entry` bytes in the sort list at `sort`.
        unsafe fn fit(&mut self, sort: usize, width: usize, entry: usize, more: usize) {
            let (data, len, capacity) = (read_word(sort, width), read_word(sort + width, width), read_word(sort + 2 * width, width));
            if data == 0 || len + more <= capacity {
                return;
            }
            let bytes = (len + more) * entry;
            if self.buffer.len() < bytes {
                let mut grown = vec![0u8; bytes.next_power_of_two()];
                std::ptr::copy_nonoverlapping(data as *const u8, grown.as_mut_ptr(), len * entry);
                self.buffer = grown;
            } else if data != self.buffer.as_ptr() as usize {
                std::ptr::copy_nonoverlapping(data as *const u8, self.buffer.as_mut_ptr(), len * entry);
            }
            self.game.get_or_insert(GameSort { at: sort, width, data, len, capacity });
            write_word(sort, self.buffer.as_ptr() as usize, width);
            write_word(sort + 2 * width, self.buffer.len() / entry, width);
        }

        /// Puts the game's list back, with the entries the game left of its own: none of the lists', and fewer than
        /// it had when its render dropped some.
        unsafe fn give_back(&mut self) {
            if let Some(GameSort { at, width, data, len, capacity }) = self.game.take() {
                let left = read_word(at + width, width).min(len);
                write_word(at, data, width);
                write_word(at + width, left, width);
                write_word(at + 2 * width, capacity, width);
            }
        }
    }

    #[cfg(test)]
    mod append_tests {
        use super::*;
        use crate::anchor::{self, Frame, Unit};

        #[cfg(target_pointer_width = "64")]
        fn layout() -> &'static Layout {
            &Layout::X64
        }

        #[cfg(target_pointer_width = "32")]
        fn layout() -> &'static Layout {
            &Layout::X86
        }

        #[test]
        fn each_run_goes_to_the_target_sort_layer_and_order_of_its_place() {
            let _turn = crate::scene::WISHING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let layout = layout();
            let (render, width) = (&layout.render, layout.pointer_bytes);
            let scene = render.scene.unwrap();
            let mut module = vec![0u8; render.vertices + render.index_buffer + 4 * width];
            let (mut vertex_data, mut index_data) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
            let mut queue = vec![0u8; render.queue_count + 16];
            let mut sort = vec![0u8; 16 * render.sort_entry_bytes];
            let (module_at, queue_at, sort_at) = (module.as_mut_ptr() as usize, queue.as_mut_ptr() as usize, sort.as_mut_ptr() as usize);
            let (vertices, indices) = (module_at + render.vertices, module_at + render.vertices + render.index_buffer);
            unsafe {
                write_word(vertices, vertex_data.len() / 4, width);
                write_word(vertices + 2 * width, vertex_data.as_mut_ptr() as usize, width);
                write_word(indices, index_data.len() / 2, width);
                write_word(indices + 2 * width, index_data.as_mut_ptr() as usize, width);
                std::ptr::write_unaligned(sort_at as *mut u16, scene.sprite_layer);
                std::ptr::write_unaligned((sort_at + 2) as *mut u16, 3);
                write_word(sort_at + render.sort_entry_bytes - width, queue_at, width);
                write_word(queue_at + render.queue_sort, sort_at, width);
                write_word(queue_at + render.queue_sort + width, 1, width);
                write_word(queue_at + render.queue_sort + 2 * width, 16, width);
                std::ptr::write_unaligned((queue_at + render.queue_count) as *mut u16, 1);
            }
            let unit = Unit { id: 9, collision: [10.0, 10.0, 50.0, 50.0], picture: None, orders: Some((3, 3)) };
            anchor::set_frame(Some(Frame { size: [640.0, 480.0], game: [640.0, 480.0], units: vec![unit], ..Frame::default() }));
            let mut mesh = Mesh::default();
            let quad = [Vertex::default(); 4];
            let places = [
                Depth::Console,
                Depth::Layer(bwrapi_protocol::draw::layer::CURSOR),
                Depth::Under(9),
                Depth::Over(9),
                Depth::Layer(bwrapi_protocol::draw::layer::TERRAIN),
                Depth::Under(8),
            ];
            let inks = [
                Ink::Canvas,
                Ink::Atlas { page: 0 },
                Ink::Layer { sheet: 0 },
                Ink::Layer { sheet: 1 },
                Ink::Letters { page: 0 },
                Ink::Atlas { page: 0 },
            ];
            for (place, ink) in places.into_iter().zip(inks) {
                mesh.place = place;
                mesh.push(ink, quad);
            }
            let textures = Textures { canvas: 0x11, layers: &[0x22, 0x23], filter: 0, atlas: &[0x33], letters: &[0x44] };
            unsafe { append(&mesh, module_at, layout, render, queue_at, [1.0; 2], textures) };
            anchor::set_frame(None);
            let entry = |at: usize| sort_at + at * render.sort_entry_bytes;
            let read = |at: usize| unsafe {
                let command = read_word(entry(at) + render.sort_entry_bytes - width, width);
                let layer = std::ptr::read_unaligned(entry(at) as *const u16);
                let order = std::ptr::read_unaligned((entry(at) + 2) as *const u16);
                (read_u32(command + render.command.render_target), layer, order, read_word(command + render.command.textures, width))
            };
            assert_eq!(unsafe { read_word(queue_at + render.queue_sort + width, width) }, 6, "a unit whose pictures were not found is left out");
            assert_eq!(read(0).2, 7, "the game's sprite spread to leave room under and over it");
            assert_eq!(read(1), (render_target::SCREEN, render.layer, 1, 0x11));
            assert_eq!(read(2), (render_target::SCREEN, scene.cursor_over_layer, 2, 0x33));
            assert_eq!(read(3), (render_target::WORLD, scene.sprite_layer, 6, 0x22));
            assert_eq!(read(4), (render_target::WORLD, scene.sprite_layer, 8, 0x23));
            assert_eq!(read(5), (render_target::WORLD, scene.terrain_layer, 5, 0x44));
            assert_eq!(unsafe { std::ptr::read_unaligned((queue_at + render.queue_count) as *const u16) }, 6);
        }
    }

    #[cfg(test)]
    mod lent_sort_tests {
        use super::*;

        const WIDTH: usize = std::mem::size_of::<usize>();
        const ENTRY: usize = 8;

        /// A sort list header `{data, length, capacity}` over `capacity` entries, the first `length` numbered from 1.
        struct GameList {
            header: [usize; 3],
            entries: Vec<u64>,
        }

        impl GameList {
            fn new(length: usize, capacity: usize) -> Box<Self> {
                let mut list =
                    Box::new(Self { header: [0; 3], entries: (1..=capacity as u64).map(|n| if n as usize <= length { n } else { 0 }).collect() });
                list.header = [list.entries.as_ptr() as usize, length, capacity];
                list
            }

            fn at(&self) -> usize {
                self.header.as_ptr() as usize
            }

            fn appended(&mut self, more: usize) {
                let (data, length) = (self.header[0] as *mut u64, self.header[1]);
                for index in length..length + more {
                    unsafe { data.add(index).write(100 + index as u64) };
                }
                self.header[1] += more;
            }
        }

        #[test]
        fn a_list_with_room_is_not_lent() {
            let game = GameList::new(3, 8);
            let mut lent = LentSort { buffer: Vec::new(), game: None };
            let before = game.header;
            unsafe { lent.fit(game.at(), WIDTH, ENTRY, 5) };
            assert_eq!(game.header, before);
            unsafe { lent.give_back() };
            assert_eq!(game.header, before);
        }

        #[test]
        fn a_full_list_is_lent_with_the_game_entries_and_given_back_without_the_lists() {
            let mut game = GameList::new(4, 4);
            let mut lent = LentSort { buffer: Vec::new(), game: None };
            let before = game.header;
            unsafe { lent.fit(game.at(), WIDTH, ENTRY, 3) };
            assert_ne!(game.header[0], before[0]);
            assert!(game.header[2] >= 7 && game.header[1] == 4);
            let copied = unsafe { std::slice::from_raw_parts(game.header[0] as *const u64, 4) };
            assert_eq!(copied, [1, 2, 3, 4]);
            game.appended(3);
            unsafe { lent.fit(game.at(), WIDTH, ENTRY, 1) };
            unsafe { lent.give_back() };
            assert_eq!(game.header, before);
            assert_eq!(game.entries[..4], [1, 2, 3, 4]);
        }

        #[test]
        fn what_the_game_dropped_in_its_render_stays_dropped() {
            for left in [0, 2] {
                let mut game = GameList::new(4, 4);
                let mut lent = LentSort { buffer: Vec::new(), game: None };
                unsafe { lent.fit(game.at(), WIDTH, ENTRY, 2) };
                game.appended(2);
                game.header[1] = left;
                unsafe { lent.give_back() };
                assert_eq!(game.header[1], left);
                assert_eq!(game.header[2], 4);
            }
        }
    }

    /// The game texture a sheet is copied into, made while the device of `generation` was in use, and the device's
    /// texture behind it. A layer made without the device's texture, the game's having failed or being of another
    /// kind, leaves the atlas to draw, and is not made again for that renderer and size. Once the window changed size
    /// the game fills a new texture with the pixels it was made from only when it next draws, over what was copied into
    /// it at the update that made it: `fresh` until the next update.
    struct Layer {
        texture: Texture,
        generation: u64,
        device: Option<gpu::GameTexture>,
        fresh: bool,
    }

    impl Layer {
        const fn new() -> Self {
            Self { texture: Texture::none(), generation: 0, device: None, fresh: false }
        }

        fn holds(&self, renderer: usize, size: (u32, u32), generation: u64) -> bool {
            self.made_for(renderer, size, generation) && self.device.is_some() && !self.fresh
        }

        fn made_for(&self, renderer: usize, size: (u32, u32), generation: u64) -> bool {
            let texture = &self.texture;
            texture.renderer == renderer && (texture.width, texture.height) == (size.0 as usize, size.1 as usize) && self.generation == generation
        }

        fn usable(&self, renderer: usize, size: (u32, u32), generation: u64) -> bool {
            !self.made_for(renderer, size, generation) || self.device.is_some()
        }
    }

    /// The renderer's texture filter: the canvas shows its pixels as they are, the atlas smooths a scaled image.
    mod sampling {
        pub const NEAREST: u8 = 0;
        pub const LINEAR: u8 = 1;
    }

    /// The textures a mesh's inks draw from; 0 for one it has none of.
    struct Textures<'a> {
        canvas: usize,
        layers: &'a [usize],
        filter: usize,
        atlas: &'a [usize],
        letters: &'a [usize],
    }

    /// The texture of the filter shown last; it is made again only when the filter or the window height changes.
    struct FilterPicture {
        shown: Option<(Filter, (usize, usize))>,
        canvas: Canvas,
        pending: Option<Rect>,
        mesh: Mesh,
    }

    /// A game texture and the `sampling` it was made with.
    struct Texture {
        renderer: usize,
        handle: usize,
        width: usize,
        height: usize,
        filter: u8,
    }

    impl Texture {
        const fn none() -> Self {
            Self { renderer: 0, handle: 0, width: 0, height: 0, filter: sampling::NEAREST }
        }
    }

    unsafe fn read_u32(address: usize) -> u32 {
        std::ptr::read_unaligned(address as *const u32)
    }

    unsafe fn read_f32(address: usize) -> f32 {
        std::ptr::read_unaligned(address as *const f32)
    }

    /// The renderer's vtable pointer (first field of the renderer object).
    pub(crate) fn renderer_slot(memory: &InProcessMemory, layout: &Layout) -> Option<usize> {
        memory.module_pointer(layout.render.renderer, layout.pointer_bytes)
    }

    /// Whether the renderer carries the lists, so a new list shows on the next render.
    pub(crate) fn hooked() -> bool {
        COPY.source() != 0
    }

    pub(crate) fn renderer_vtable(current: usize) -> usize {
        let Some((memory, layout)) = hook::game_state() else {
            return current;
        };
        let render = &layout.render;
        let handler = render_hook as *const () as usize;
        let fitted = COPY.fit(memory, layout, current, render.vtable_entries, render.render_entry, handler);
        if fitted != current {
            // A renderer the game built holds the game's own vtable, whatever address it got: no texture of an earlier one is its own.
            lock(&TEXTURE).handle = 0;
            lock(&FILTER_TEXTURE).handle = 0;
            lock(&LAYERS).clear();
            gpu::reset();
        }
        fitted
    }

    member_fn! {
        unsafe fn render_hook(renderer: usize, queue: usize, width: u32, height: u32) -> usize {
            if let Some((memory, layout)) = hook::game_state() {
                let _ = panic::catch_unwind(AssertUnwindSafe(|| {
                    // The renderer runs inside the game's own render call on the game thread, where nothing is freed under a read.
                    let _reads = unsafe { GameThreadReads::enter() };
                    note_screen(&layout.render, queue, width, height);
                    crate::callback::invoke_render();
                    crate::scene::apply(memory, layout, queue, width, height);
                    crate::anchor::update(memory, layout, width, height);
                    let hidden = super::HIDDEN.load(Ordering::Acquire);
                    if hidden != 0 {
                        unsafe { hide_parts(layout, queue, hidden) };
                    }
                    if super::DEVICE_WANTED.load(Ordering::Acquire) {
                        gpu::want();
                    }
                    draw(memory, layout, renderer, queue, width, height);
                    filter(memory, layout, renderer, queue, width, height);
                    crate::outside::rendered();
                }));
            }
            let result = COPY.original()(renderer, queue, width, height);
            unsafe { lock(&LENT_SORT).give_back() };
            result
        }
    }

    /// What the game's draw commands of this update say of the screen: the size it renders at and whether it draws HD.
    fn note_screen(render: &RenderLayout, queue: usize, width: u32, height: u32) {
        let size = if width == 0 || height == 0 { 0 } else { u64::from(width) << 32 | u64::from(height) };
        RENDER_SIZE.store(size, Ordering::Relaxed);
        if let Some(hd) = unsafe { queue_is_hd(render, queue) } {
            RENDER_HD.store(u8::from(hd != 0), Ordering::Relaxed);
        }
    }

    /// The `is_hd` of the last draw command in the queue; `None` for an empty queue.
    unsafe fn queue_is_hd(render: &RenderLayout, queue: usize) -> Option<u32> {
        let count = std::ptr::read_unaligned((queue + render.queue_count) as *const u16) as usize;
        let last = count.checked_sub(1)?;
        Some(read_u32(queue + last * render.command_bytes + render.command.is_hd))
    }

    /// The size `text` takes in a list of `sharp` or game pixels, as that list draws it, in the font `font`.
    pub(crate) fn text_size(text: &[u8], font: usize, sharp: bool) -> Result<(i32, i32), DrawError> {
        if !hook::on_game_thread() {
            return Err(DrawError::OffGameThread);
        }
        let (memory, layout) = hook::game_state().ok_or(DrawError::NoFrameHook)?;
        let window = match sharp {
            true => {
                let size = RENDER_SIZE.load(Ordering::Relaxed);
                (size != 0).then(|| (f64::from((size >> 32) as u32), f64::from(size as u32))).ok_or(DrawError::NoScreen)?
            }
            false => (0.0, 0.0),
        };
        let _reads = unsafe { GameThreadReads::enter() };
        let unit = match sharp {
            true => {
                let view = view(memory, layout, &layout.render, window).ok_or(DrawError::NoScreen)?;
                Space { view: &view, sharp, text: &[], pixels: 0 }.unit()
            }
            false => (1.0, 1.0),
        };
        let mut glyphs = GameGlyphs { module: memory.main_module().base_address, layout, fonts: &layout.fonts, heights: [None; 4], scale: 1.0 };
        let bitmap = if sharp { None } else { FONTS.get().and_then(|fonts| fonts.get(font)) };
        let (width, height) = measure(text, font, unit, bitmap, &mut glyphs);
        Ok((width.round() as i32, height.round() as i32))
    }

    /// Drops from the queue, before the game draws it, the game's own commands for the parts in `hidden`: the world (its
    /// offscreen target) or the HUD (the screen commands above the world's layers, keeping the overlay and the cursor).
    unsafe fn hide_parts(layout: &Layout, queue: usize, hidden: u32) {
        let render = &layout.render;
        let width = layout.pointer_bytes;
        let fields = &render.command;
        let sort = queue + render.queue_sort;
        let sort_data = read_word(sort, width);
        let sort_len = read_word(sort + width, width);
        if sort_data == 0 {
            return;
        }
        let world = hidden & super::HIDDEN_WORLD != 0;
        let hud = hidden & super::HIDDEN_HUD != 0;
        for i in 0..sort_len {
            let entry = sort_data + i * render.sort_entry_bytes;
            let layer = std::ptr::read_unaligned(entry as *const u16);
            let command = read_word(entry + render.sort_entry_bytes - width, width);
            if command == 0 {
                continue;
            }
            let target = read_u32(command + fields.render_target);
            let drop = match target {
                render_target::SCREEN => hud && layer >= render.hud_layer && layer != render.layer,
                render_target::WORLD => world,
                _ => false,
            };
            if drop {
                std::ptr::write_unaligned((command + fields.vertex_count) as *mut u32, 0);
                std::ptr::write_unaligned((command + fields.used_count) as *mut u32, 0);
            }
        }
    }

    fn draw(memory: &InProcessMemory, layout: &Layout, renderer: usize, queue: usize, target_width: u32, target_height: u32) {
        if !any() {
            return;
        }
        let render = &layout.render;
        let module = memory.main_module().base_address;
        let Some(view) = view(memory, layout, render, (f64::from(target_width), f64::from(target_height))) else {
            return;
        };
        let mut palette_bytes = [0u8; 1024];
        if memory.read_into(module + render.palette, &mut palette_bytes).is_err() {
            return;
        }
        let palette: Palette = std::array::from_fn(|index| {
            let [red, green, blue, _] = std::array::from_fn(|byte| palette_bytes[index * 4 + byte]);
            u32::from_le_bytes([red, green, blue, 0xff])
        });
        let fonts = FONTS.get();
        let mut picture = lock(&PICTURE);
        let picture = picture.get_or_insert_with(Picture::default);
        let sources = taken_lists();
        let lists = picture.motion.frame(motion::now(), &sources);
        show_pixels(&lists, &mut picture.shown_pixels);
        MOVING.store(lists.iter().any(|list| list.live.iter().any(|live| live.moving)), Ordering::Release);
        if lists.iter().any(|list| list.live.iter().zip(&list.shapes).any(|(live, shape)| live.moving && !list.quad(shape))) {
            picture.canvas_motion += 1;
        }
        let scene = Scene::now(&view, target_height, fonts.is_some(), picture.canvas_motion);
        let width = layout.pointer_bytes;
        let size = (target_width, target_height);
        let mut layers = lock(&LAYERS);
        let generation = GENERATION.load(Ordering::Acquire);
        let device = gpu::device()
            .filter(|device| layers.iter().all(|layer| layer.usable(renderer, size, *device)))
            .filter(|_| picture.fallback != Some(generation));
        picture.layered = device.is_some();
        match device {
            Some(device) => {
                picture.sent.follow(device, &lock(&IMAGES), &mut Device);
                if !picture.atlas.pages.is_empty() {
                    picture.atlas = Atlas::default();
                    unsafe { release_all(&mut lock(&ATLAS_TEXTURES), render, renderer, width) };
                }
                if !picture.letters.pages.is_empty() {
                    picture.letters = LetterPages::default();
                    unsafe { release_all(&mut lock(&LETTER_TEXTURES), render, renderer, width) };
                }
            }
            None => picture.atlas.follow(&lock(&IMAGES)),
        }
        let redraw = !picture.shows(&scene, &palette);
        if !redraw {
            for ((list, _), now) in picture.layers.iter_mut().zip(&lists) {
                *list = Arc::clone(now);
            }
        }
        if !redraw && picture.blank() {
            return;
        }
        let mut font_colors: FontColors = [[0; 8]; 24];
        if memory.read_into(module + render.font_colors, font_colors.as_flattened_mut()).is_err() {
            return;
        }
        let game = GameColors { palette: &palette, font: &font_colors };
        let scale = target_height as f32 / view.height as f32;
        let mut glyphs = GameGlyphs { module, layout, fonts: &layout.fonts, heights: [None; 4], scale };
        picture.known = layers.iter().map(|layer| device.is_some_and(|device| layer.holds(renderer, size, device))).collect();
        layers.iter_mut().for_each(|layer| layer.fresh = false);
        let changes = gpu::image_changes();
        picture.everything = changes != picture.image_changes;
        picture.image_changes = changes;
        picture.shared = gpu::shared_images();
        if redraw || picture.arrived(&mut glyphs) {
            picture.draw(scene, &view, game, fonts, &lists, &mut glyphs);
        } else {
            picture.compose(&view, game, &mut glyphs);
        }
        let mut layer_textures = Vec::new();
        if let (true, Some(device)) = (picture.layered, device) {
            let count = picture.sheets.count();
            let kept = count.min(layers.len());
            for mut layer in layers.drain(kept..) {
                unsafe { release(&mut layer.texture, render, renderer, width) };
            }
            layers.resize_with(count, Layer::new);
            layer_textures = layers.iter_mut().map(|layer| unsafe { sheet_texture(layer, render, renderer, width, size, device) }).collect();
            if layer_textures.contains(&None) {
                picture.fallback = Some(generation);
                picture.layered = false;
                picture.atlas.follow(&lock(&IMAGES));
                picture.compose(&view, game, &mut glyphs);
            } else {
                let glass: Vec<_> = (picture.work.iter().enumerate())
                    .filter(|(sheet, work)| picture.sheets.glassy(*sheet) && !work.regions.is_empty())
                    .filter_map(|(sheet, work)| {
                        Some((layers[sheet].device.as_ref()?, Arc::clone(&work.prims), work.regions.clone(), work.kept.clone()))
                    })
                    .collect();
                let armed = !glass.is_empty() && gpu::arm_glass(glass, size.0, size.1);
                for (sheet, work) in picture.work.iter().enumerate().filter(|(_, work)| !work.regions.is_empty()) {
                    if armed && picture.sheets.glassy(sheet) {
                        continue;
                    }
                    let composed = gpu::compose(size.0, size.1, &work.prims, &work.regions, &work.kept);
                    let copied = composed.is_some() && layers[sheet].device.as_ref().is_some_and(|target| gpu::copy_into(target, &work.regions));
                    if !copied || composed == Some(true) {
                        picture.sheets.forget(work);
                    }
                }
            }
        }
        if picture.overflowed {
            picture.fallback = Some(generation);
        }
        if picture.mesh.quads.is_empty() {
            return;
        }
        let texture = match picture.canvas.as_ref() {
            Some(canvas) => unsafe { show(canvas, &mut picture.pending, &mut lock(&TEXTURE), render, renderer, width, sampling::NEAREST) },
            None => 0,
        };
        let layer_textures: Vec<usize> = layer_textures.into_iter().map(|texture| texture.unwrap_or(0)).collect();
        let mut pages = lock(&ATLAS_TEXTURES);
        pages.resize_with(picture.atlas.pages.len(), Texture::none);
        let used = |page: usize| picture.mesh.runs.iter().any(|run| run.ink == Ink::Atlas { page });
        let atlas: Vec<usize> = (picture.atlas.pages.iter_mut().zip(pages.iter_mut()).enumerate())
            .map(|(index, (page, texture))| match used(index) {
                true => {
                    let filter = if page.nearest { sampling::NEAREST } else { sampling::LINEAR };
                    unsafe { show(&page.canvas, &mut page.pending, texture, render, renderer, width, filter) }
                }
                false => 0,
            })
            .collect();
        let mut letter_textures = lock(&LETTER_TEXTURES);
        letter_textures.resize_with(picture.letters.pages.len(), Texture::none);
        let drawn = |page: usize| picture.mesh.runs.iter().any(|run| run.ink == Ink::Letters { page });
        let letters: Vec<usize> = (picture.letters.pages.iter_mut().zip(letter_textures.iter_mut()).enumerate())
            .map(|(index, ((page, _), texture))| match drawn(index) {
                true => unsafe { show(&page.canvas, &mut page.pending, texture, render, renderer, width, sampling::LINEAR) },
                false => 0,
            })
            .collect();
        let target = [1.0 / target_width.max(1) as f32, 1.0 / target_height.max(1) as f32];
        let textures = Textures { canvas: texture, layers: &layer_textures, filter: 0, atlas: &atlas, letters: &letters };
        unsafe { append(&picture.mesh, module, layout, render, queue, target, textures) };
    }

    /// The game texture of a sheet, made the first time for this renderer, size and device; `None` when the device's
    /// texture behind it could not be had.
    unsafe fn sheet_texture(
        layer: &mut Layer,
        render: &RenderLayout,
        renderer: usize,
        width: usize,
        size: (u32, u32),
        generation: u64,
    ) -> Option<usize> {
        if !layer.made_for(renderer, size, generation) {
            release(&mut layer.texture, render, renderer, width);
            let mut blank = Vec::new();
            let bytes = size.0 as usize * size.1 as usize * 4;
            let (handle, device) = match blank.try_reserve_exact(bytes) {
                Ok(()) => {
                    blank.resize(bytes, 0u8);
                    let create = renderer_entry(render.create_texture_entry, width);
                    gpu::capture_created(size.0, size.1, || create(renderer, 0, blank.as_ptr().cast(), bytes, size.0, size.1, sampling::NEAREST, 0))
                }
                Err(_) => (0, None),
            };
            let device = device.filter(|_| handle != 0);
            *layer = Layer {
                texture: Texture { renderer, handle, width: size.0 as usize, height: size.1 as usize, filter: sampling::NEAREST },
                generation,
                device,
                fresh: true,
            };
        }
        layer.device.as_ref().map(|_| layer.texture.handle)
    }

    /// Releases `texture` when it is one of `renderer`'s.
    unsafe fn release(texture: &mut Texture, render: &RenderLayout, renderer: usize, width: usize) {
        if texture.handle != 0 && texture.renderer == renderer {
            renderer_entry(render.release_texture_entry, width)(renderer, &mut texture.handle);
        }
        texture.handle = 0;
    }

    /// Releases the textures of `renderer` among `textures` and forgets them all.
    unsafe fn release_all(textures: &mut Vec<Texture>, render: &RenderLayout, renderer: usize, width: usize) {
        for texture in textures.iter_mut().filter(|texture| texture.handle != 0 && texture.renderer == renderer) {
            renderer_entry(render.release_texture_entry, width)(renderer, &mut texture.handle);
        }
        textures.clear();
    }

    /// One full-screen quad over everything the game and the lists drew, on the lists' sort layer and after them.
    fn filter(memory: &InProcessMemory, layout: &Layout, renderer: usize, queue: usize, target_width: u32, target_height: u32) {
        let Some(filter) = current_filter() else {
            return;
        };
        let render = &layout.render;
        let size = filter_size(filter.kind, target_height);
        let mut guard = lock(&FILTER_PICTURE);
        let picture = guard.get_or_insert_with(|| {
            let mut mesh = Mesh::default();
            mesh.filter();
            FilterPicture { shown: None, canvas: Canvas::new(0, 0), pending: None, mesh }
        });
        if picture.shown != Some((filter, size)) {
            if (picture.canvas.width(), picture.canvas.height()) != size {
                picture.canvas.resize(size.0, size.1);
            }
            let pixels = filter_pixels(&filter, size);
            for (at, pixel) in pixels.into_iter().enumerate() {
                picture.canvas.plot((at % size.0) as i64, (at / size.0) as i64, pixel);
            }
            picture.pending = Some(Rect { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 });
            picture.shown = Some((filter, size));
        }
        let texture = unsafe {
            show(&picture.canvas, &mut picture.pending, &mut lock(&FILTER_TEXTURE), render, renderer, layout.pointer_bytes, sampling::NEAREST)
        };
        let target = [1.0 / target_width.max(1) as f32, 1.0 / target_height.max(1) as f32];
        let module = memory.main_module().base_address;
        unsafe {
            append(
                &picture.mesh,
                module,
                layout,
                render,
                queue,
                target,
                Textures { canvas: 0, layers: &[], filter: texture, atlas: &[], letters: &[] },
            )
        };
    }

    fn view(memory: &InProcessMemory, layout: &Layout, render: &RenderLayout, window: (f64, f64)) -> Option<View> {
        let module = memory.main_module();
        let width = memory.module_u32(layout.scalars.game_screen_offset).ok()?;
        let screen = module.range_address(layout.scalars.screen_position_offset, 8)?;
        let map = (memory.u32_at(screen).ok()? as i32, memory.u32_at(screen + 4).ok()? as i32);
        let mouse = layout.mouse;
        let mouse = (|| {
            let cell = memory.module_pointer(mouse.pointer, layout.pointer_bytes)?;
            let base = memory.pointer_at(cell, layout.pointer_bytes)?;
            Some((memory.u32_at(base + mouse.offset).ok()? as i32, memory.u32_at(base + mouse.offset + 4).ok()? as i32))
        })()
        .unwrap_or((0, 0));
        let zoom = memory.module_u32(layout.scalars.game_screen_zoom_offset).map_or(1.0, f32::from_bits);
        let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        let height = f64::from(render.screen_height);
        // The menus have no game screen and are drawn on the 4:3 screen the game scales to the window.
        let width = if width != 0 { bwrapi_engine::decode::scalars::game_screen_width(width, zoom) } else { height * 4.0 / 3.0 };
        Some(View { width, height, window, place: bitmap::View { map, mouse, zoom }, targets: crate::anchor::frame() })
    }

    /// The game's own function at `entry` of the renderer's vtable.
    unsafe fn renderer_entry<C: Convention<A, R>, A, R>(entry: Entry<C, A, R>, width: usize) -> C::Pointer {
        entry.at(read_word(COPY.source() + entry.index * width, width))
    }

    unsafe fn show(
        canvas: &Canvas,
        pending: &mut Option<Rect>,
        texture: &mut Texture,
        render: &RenderLayout,
        renderer: usize,
        width: usize,
        filter: u8,
    ) -> usize {
        let size = (canvas.width(), canvas.height());
        let pixels = canvas.pixels();
        let own = texture.handle != 0 && texture.renderer == renderer;
        if own && (texture.width, texture.height) == size && texture.filter == filter {
            if let Some(rect) = pending.take() {
                let update = renderer_entry(render.update_texture_entry, width);
                let first = rect.top as usize * size.0 + rect.left as usize;
                let (w, h) = ((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32);
                let at = pixels[first..].as_ptr().cast::<u8>();
                update(renderer, texture.handle, rect.left as u32, rect.top as u32, w, h, at, size.0 as u32, 0, filter, 0);
            }
            return texture.handle;
        }
        if own {
            renderer_entry(render.release_texture_entry, width)(renderer, &mut texture.handle);
        }
        let create = renderer_entry(render.create_texture_entry, width);
        let handle = create(renderer, 0, pixels.as_ptr().cast(), std::mem::size_of_val(pixels), size.0 as u32, size.1 as u32, filter, 0);
        *texture = Texture { renderer, handle, width: size.0, height: size.1, filter };
        *pending = None;
        handle
    }

    struct GameGlyphs<'a> {
        module: usize,
        layout: &'a Layout,
        fonts: &'a FontLayout,
        heights: [Option<f32>; 4],
        scale: f32,
    }

    impl GameGlyphs<'_> {
        fn font(&self, fonts: &FontLayout, font: usize) -> Option<usize> {
            if font >= fonts.count {
                return None;
            }
            let at = self.module + fonts.table + font * self.layout.pointer_bytes;
            Some(unsafe { read_word(at, self.layout.pointer_bytes) }).filter(|font| *font != 0)
        }

        unsafe fn find(&self, fonts: &FontLayout, set: usize, character: u32) -> Option<usize> {
            let width = self.layout.pointer_bytes;
            let mut node = read_word(set + fonts.glyph_tree, width);
            // A balanced tree of every Unicode character is shallower.
            for _ in 0..64 {
                if node == 0 {
                    return None;
                }
                let key = read_u32(node + fonts.node_key);
                if key == character {
                    return Some(node + fonts.node_glyph);
                }
                node = read_word(node + if character < key { fonts.node_left } else { fonts.node_right }, width);
            }
            None
        }
    }

    impl Glyphs for GameGlyphs<'_> {
        fn glyph(&mut self, font: usize, character: char) -> Option<Glyph> {
            let fonts = self.fonts;
            let set = unsafe { read_word(self.font(fonts, font)? + fonts.glyph_set, self.layout.pointer_bytes) };
            if set == 0 {
                return None;
            }
            let code = character as u32;
            let record = match unsafe { self.find(fonts, set, code) } {
                Some(record) => record,
                None => {
                    unsafe { fonts.cache_glyph.at(self.module)(set, code) };
                    unsafe { self.find(fonts, set, code) }?
                }
            };
            let pair = |offset: usize| unsafe { [read_f32(record + offset), read_f32(record + offset + 4)] };
            Some(Glyph {
                page: unsafe { read_u32(record + fonts.glyph_page) },
                bearing: pair(fonts.glyph_bearing),
                size: pair(fonts.glyph_size),
                atlas: pair(fonts.glyph_atlas),
                advance: unsafe { read_f32(record + fonts.glyph_advance) },
            })
        }

        fn line_height(&mut self, font: usize) -> f32 {
            if let Some(height) = self.heights.get(font).copied().flatten() {
                return height;
            }
            let fonts = self.fonts;
            let height = (|| {
                let glyphs = unsafe { read_word(self.font(fonts, font)? + fonts.glyphs, self.layout.pointer_bytes) };
                (glyphs != 0).then(|| f32::from(unsafe { *((glyphs + fonts.height_byte) as *const u8) }))
            })()
            .unwrap_or(0.0);
            if let Some(slot) = self.heights.get_mut(font) {
                *slot = Some(height);
            }
            height
        }

        fn atlas_size(&self) -> f32 {
            self.fonts.atlas_size as f32
        }
        fn pixel_scale(&mut self, font: usize) -> f32 {
            let fonts = self.fonts;
            self.font(fonts, font).map(|object| unsafe { read_f32(object + fonts.outline + 4) }).filter(|scale| *scale > 0.0).unwrap_or(self.scale)
        }
    }

    /// Appends one command per run on the sort layer, after the game's own; what no longer fits is left out.
    unsafe fn append(mesh: &Mesh, module: usize, layout: &Layout, render: &RenderLayout, queue: usize, target: [f32; 2], textures: Textures) {
        let width = layout.pointer_bytes;
        let fields = &render.command;
        let count_at = queue + render.queue_count;
        let mut count = std::ptr::read_unaligned(count_at as *const u16) as usize;
        let sort = queue + render.queue_sort;
        lock(&LENT_SORT).fit(sort, width, render.sort_entry_bytes, mesh.runs.len());
        let (sort_data, mut sort_len, sort_cap) = (read_word(sort, width), read_word(sort + width, width), read_word(sort + 2 * width, width));
        let scene = render.scene;
        let frame = crate::anchor::frame();
        let spread = match scene {
            Some(scene) if sort_data != 0 && mesh.runs.iter().any(|run| run.place.by_unit()) => {
                crate::anchor::spread_sprites(sort_data, sort_len, render.sort_entry_bytes, scene.sprite_layer)
            }
            _ => false,
        };
        let vertices = module + render.vertices;
        let vertex_capacity = read_word(vertices, width) * 4;
        let mut vertex_used = read_word(vertices + width, width);
        let vertex_data = read_word(vertices + 2 * width, width);
        let indices = vertices + render.index_buffer;
        let index_capacity = read_word(indices, width) * 2;
        let mut index_used = read_word(indices + width, width);
        let index_data = read_word(indices + 2 * width, width);
        let mut padding = 0;
        if sort_data == 0 || vertex_data == 0 || index_data == 0 {
            return;
        }
        // The game's own commands of this update tell the HD state.
        let is_hd = queue_is_hd(render, queue).unwrap_or(0);
        let stride = std::mem::size_of::<Vertex>();
        for run in &mesh.runs {
            let start = vertex_used.div_ceil(stride) * stride;
            let vertex_end = start + run.quads * 4 * stride;
            let index_end = index_used + run.quads * 12;
            if count >= render.queue_capacity || sort_len >= sort_cap || vertex_end > vertex_capacity || index_end > index_capacity {
                break;
            }
            let slot = match (run.place, scene) {
                (Depth::Console, _) => Some((render_target::SCREEN, render.layer, None)),
                (place, Some(scene)) if spread || !place.by_unit() => place.slot(&scene, render.layer, frame.as_deref()),
                _ => None,
            };
            let Some((goes_to, sort_layer, order)) = slot else { continue };
            let (texture, second, shader, constants) = match run.ink {
                Ink::Canvas => (textures.canvas, 0, render.color_shader, color_constants(target)),
                Ink::Layer { sheet } => (textures.layers.get(sheet).copied().unwrap_or(0), 0, render.color_shader, color_constants(target)),
                Ink::Filter => (textures.filter, 0, render.color_shader, color_constants(target)),
                Ink::Atlas { page } => (textures.atlas.get(page).copied().unwrap_or(0), 0, render.color_shader, color_constants(target)),
                Ink::Letters { page } => (textures.letters.get(page).copied().unwrap_or(0), 0, render.color_shader, color_constants(target)),
                Ink::Glyphs { font, page } => {
                    let fonts = &layout.fonts;
                    let holder = fonts.page_texture.at(module)(module + fonts.pages, page);
                    let texture = if holder == 0 { 0 } else { read_word(holder + fonts.holder_texture, width) };
                    (texture, read_word(module + render.blank_texture, width), render.text_shader, glyph_constants(module, layout, fonts, font))
                }
            };
            if texture == 0 {
                continue;
            }
            std::ptr::copy_nonoverlapping(mesh.quads[run.first..].as_ptr().cast::<u8>(), (vertex_data + start) as *mut u8, run.quads * 4 * stride);
            let index = (index_data + index_used) as *mut u16;
            for quad in 0..run.quads {
                let base = (quad * 4) as u16;
                for (offset, corner) in [0u16, 1, 2, 0, 2, 3].into_iter().enumerate() {
                    index.add(quad * 6 + offset).write_unaligned(base + corner);
                }
            }
            let command = queue + count * render.command_bytes;
            std::ptr::write_bytes(command as *mut u8, 0, render.command_bytes);
            let put_u32 = |offset: usize, value: u32| std::ptr::write_unaligned((command + offset) as *mut u32, value);
            put_u32(fields.render_target, goes_to);
            put_u32(fields.is_hd, is_hd);
            write_word(command + fields.textures, texture, width);
            write_word(command + fields.textures + width, second, width);
            put_u32(fields.draw_mode, render.triangle_mode);
            put_u32(fields.shader, shader);
            write_word(command + fields.vertex_offset, start, width);
            write_word(command + fields.index_offset, index_used, width);
            put_u32(fields.vertex_count, (run.quads * 4) as u32);
            put_u32(fields.used_count, (run.quads * 4) as u32);
            std::ptr::write_unaligned((command + fields.order_mark) as *mut u16, 0xffff);
            for (index, value) in constants.into_iter().enumerate() {
                std::ptr::write_unaligned((command + fields.constants + index * 4) as *mut f32, value);
            }
            let entry = sort_data + sort_len * render.sort_entry_bytes;
            std::ptr::write_bytes(entry as *mut u8, 0, render.sort_entry_bytes);
            std::ptr::write_unaligned(entry as *mut u16, sort_layer);
            std::ptr::write_unaligned((entry + 2) as *mut u16, order.unwrap_or(sort_len as u16));
            write_word(entry + render.sort_entry_bytes - width, command, width);
            padding += start - vertex_used;
            vertex_used = vertex_end;
            index_used = index_end;
            sort_len += 1;
            count += 1;
        }
        write_word(vertices + width, vertex_used, width);
        write_word(vertices + render.vertex_padding, read_word(vertices + render.vertex_padding, width) + padding, width);
        write_word(indices + width, index_used, width);
        write_word(sort + width, sort_len, width);
        std::ptr::write_unaligned(count_at as *mut u16, count as u16);
    }

    /// Color factor 1, the game's constant pattern, then the reciprocal render target size.
    fn color_constants(target: [f32; 2]) -> [f32; 20] {
        let mut constants = [0.0; 20];
        constants[..4].fill(1.0);
        constants[8..12].fill(1.0);
        constants[14] = target[0];
        constants[15] = target[1];
        constants
    }

    /// As the game's text commands carry them: the reciprocal atlas size and the font's outline.
    unsafe fn glyph_constants(module: usize, layout: &Layout, fonts: &FontLayout, font: usize) -> [f32; 20] {
        let mut constants = color_constants([1.0 / fonts.atlas_size as f32; 2]);
        let object = read_word(module + fonts.table + font * layout.pointer_bytes, layout.pointer_bytes);
        if object != 0 && *((object + fonts.outline) as *const u8) != 0 {
            let outline = read_f32(object + fonts.outline + 4);
            constants[16] = outline;
            constants[17] = outline;
            constants[18] = fonts.outline_edge;
        }
        constants
    }
}

pub(crate) use game::{hooked, load_fonts, renderer_slot, renderer_vtable};

/// The size `text` takes as the text shape `shape` of `owner` draws it in a list of `sharp` or game pixels: in the game's
/// font of `text_size` on the game's thread only, in a font of the session's on any thread (rounded up).
pub(crate) fn text_size(owner: usize, shape: &DrawShape, text: &[u8], sharp: bool) -> Result<(i32, i32), DrawError> {
    if shape.font == 0 {
        return game::text_size(text, usize::from(shape.text_size), sharp);
    }
    let (width, height) = font::measure(owner, shape.font, text, Flow::of(shape)).ok_or(DrawError::NoFont)?;
    Ok((width.ceil() as i32, height.ceil() as i32))
}

/// Sets the owner's font `number` (above 0) as [`font::set`] does.
pub(crate) fn set_font(owner: usize, number: u32, name: Option<&str>, size: f32, weight: u32, italic: bool) -> Result<(), DrawError> {
    font::set(owner, number, name, size, weight, italic).map_err(|error| match error {
        font::FontError::NoWriter => DrawError::NoTextEngine,
        font::FontError::NoFamily => DrawError::NoFontFamily,
    })
}

pub fn remove_fonts(owner: usize) {
    font::remove_owner(owner);
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: View = View {
        width: 640.0,
        height: 480.0,
        window: (1920.0, 1440.0),
        place: bitmap::View { map: (100, 200), mouse: (10, 20), zoom: 1.0 },
        targets: None,
    };

    struct Fixed;

    impl Glyphs for Fixed {
        fn glyph(&mut self, _font: usize, character: char) -> Option<Glyph> {
            let blank = character == ' ';
            Some(Glyph {
                page: u32::from(('\u{ac00}'..='\u{d7a3}').contains(&character)),
                bearing: [-1.0, -2.0],
                size: if blank { [0.0, 0.0] } else { [20.0, 24.0] },
                atlas: [100.0, 200.0],
                advance: 8.0,
            })
        }
        fn line_height(&mut self, _font: usize) -> f32 {
            10.0
        }
        fn atlas_size(&self) -> f32 {
            1000.0
        }
        fn pixel_scale(&mut self, _font: usize) -> f32 {
            2.0
        }
    }

    fn shape(kind: u8, coordinates: u8, points: [i32; 6], solid: bool) -> DrawShape {
        let [x1, y1, x2, y2, extra1, extra2] = points;
        DrawShape { kind, coordinates, solid: u8::from(solid), x1, y1, x2, y2, extra1, extra2, ..DrawShape::default() }
    }

    fn text_shape(coordinates: u8, x: i32, y: i32, text: &str, offset: usize) -> DrawShape {
        let mut shape = shape(shape_kind::TEXT, coordinates, [x, y, 0, 0, 0, 0], false);
        shape.data_offset = offset as u32;
        shape.data_len = text.len() as u32;
        shape
    }

    fn list(shapes: Vec<DrawShape>, text: &str, palette: bool) -> DrawList {
        let text_colors = std::array::from_fn(|code| code as u32);
        DrawList { shapes, text: text.as_bytes().to_vec().into(), palette, text_colors, ..DrawList::new(1) }
    }

    fn fallback(shapes: Vec<DrawShape>, text: &str) -> Mesh {
        truetype(&list(shapes, text, false), &VIEW)
    }

    fn truetype(list: &DrawList, view: &View) -> Mesh {
        let (palette, font) = game_colors();
        let used = Cell::new([0; 4]);
        let colors = Colors::new(list, GameColors { palette: &palette, font: &font }, &used);
        let mut mesh = Mesh::default();
        mesh.text(list, view, &colors, &mut Fixed, true);
        mesh
    }

    fn corners(quad: &[Vertex; 4]) -> [(f32, f32); 4] {
        quad.each_ref().map(|vertex| {
            let (x, y) = (vertex.x * 640.0, (1.0 - vertex.y) * 480.0);
            ((x * 100.0).round() / 100.0, (y * 100.0).round() / 100.0)
        })
    }

    fn game_colors() -> (Palette, FontColors) {
        let palette = std::array::from_fn(|index| 0xff00_0000 | ((index as u32) * 0x0001_0101));
        let mut font = [[0; 8]; 24];
        for (row, steps) in font.iter_mut().enumerate() {
            *steps = std::array::from_fn(|step| (row * 8 + step) as u8);
        }
        font[WHITE_ROW] = std::array::from_fn(|step| (step as u8 + 1) * 10);
        (palette, font)
    }

    fn bitmap_fonts() -> [Font; 4] {
        let mut bytes = b"FONT".to_vec();
        bytes.extend_from_slice(&[b'A', b'A', 4, 5]);
        bytes.extend_from_slice(&12u32.to_le_bytes());
        bytes.extend_from_slice(&[1, 1, 0, 0, 1]);
        std::array::from_fn(|_| Font::parse(&bytes).unwrap())
    }

    fn scene(generation: u64) -> Scene {
        Scene { generation, width: 16, height: 8, target_height: 480, map: None, mouse: None, fonts: true, motion: 0 }
    }

    #[test]
    fn the_shape_is_the_abi_record() {
        assert_eq!(std::mem::size_of::<DrawShape>(), 232);
        assert_eq!(std::mem::offset_of!(DrawShape, target_id), 160);
        assert_eq!(std::mem::offset_of!(DrawShape, x1), 4);
        assert_eq!(std::mem::offset_of!(DrawShape, color), 28);
        assert_eq!(std::mem::offset_of!(DrawShape, data_len), 36);
        assert_eq!(std::mem::offset_of!(DrawShape, anchor_x), 40);
        assert_eq!(std::mem::offset_of!(DrawShape, image), 48);
        assert_eq!(std::mem::offset_of!(DrawShape, slice), 68);
        assert_eq!(std::mem::offset_of!(DrawShape, stroke), 76);
        assert_eq!(std::mem::offset_of!(DrawShape, color2), 88);
        assert_eq!(std::mem::offset_of!(DrawShape, arc_sweep), 108);
        assert_eq!(std::mem::size_of::<Vertex>(), 20);
    }

    #[test]
    fn palette_colors_take_the_current_palette_and_the_game_text_colors() {
        let (palette, font) = game_colors();
        let used = Cell::new([0; 4]);
        let colors = Colors::new(&list(vec![], "", true), GameColors { palette: &palette, font: &font }, &used);
        assert_eq!(colors.shape(0x1234_5605), palette[5]);
        assert_eq!(colors.glyph(Pen::Code(5), 4), palette[28]);
        assert_eq!(colors.pen(0x1234_5678), Pen::Code(2), "a palette list's text starts in the game's code 2");
        assert_eq!(used.get(), [1 << 5 | 1 << 28, 0, 0, 0]);
    }

    #[test]
    fn rgba_text_steps_are_shaded_like_the_white_row() {
        let (palette, font) = game_colors();
        let used = Cell::new([0; 4]);
        let mut rgba = list(vec![], "", false);
        rgba.text_colors[4] = 0x80c0_4020;
        let colors = Colors::new(&rgba, GameColors { palette: &palette, font: &font }, &used);
        assert_eq!(colors.shape(0x1234_5678), 0x1234_5678);
        assert_eq!(colors.glyph(Pen::Code(4), 1), 0x80c0_4020);
        assert_eq!(colors.glyph(Pen::Code(4), 0), 0x8060_2010);
        assert_eq!(colors.glyph(Pen::Code(4), 3), 0x80ff_8040);
        assert_eq!(colors.glyph(Pen::Own(0x80c0_4020), 0), 0x8060_2010);
        assert_eq!(used.get()[1], 1 << 6 | 1 << 16);
    }

    #[test]
    fn rgba_text_starts_in_its_shape_color_and_a_code_of_color_0_takes_the_game_color() {
        let (palette, font) = game_colors();
        let used = Cell::new([0; 4]);
        let mut rgba = list(vec![], "", false);
        rgba.text_colors = [0; TEXT_COLORS];
        rgba.text_colors[3] = 0xff00_ff00;
        let colors = Colors::new(&rgba, GameColors { palette: &palette, font: &font }, &used);
        assert_eq!(colors.pen(0x8011_2233), Pen::Own(0x8011_2233));
        assert_eq!(colors.pen(0), Pen::Game(2));
        assert_eq!(colors.glyph(colors.pen(0), 1), palette[usize::from(font[0][1])], "color 0 is the game's default text color");
        assert_eq!(colors.glyph(Pen::Code(3), 1), 0xff00_ff00);
        assert_eq!(colors.glyph(Pen::Code(6), 1), palette[usize::from(font[usize::from(COLOR_ROWS[6])][1])]);
        rgba.text_colors[2] = 0xff12_3456;
        let colors = Colors::new(&rgba, GameColors { palette: &palette, font: &font }, &used);
        assert_eq!(colors.glyph(Pen::Game(2), 1), palette[usize::from(font[0][1])], "the starting color is the game's, not code 2's");
        assert_eq!(colors.glyph(Pen::Code(2), 1), 0xff12_3456);
        assert_eq!(colors.glyph(Pen::of_code(text_code::INVISIBLE2), 1), palette[usize::from(INVISIBLE_PIXELS[1])]);
    }

    #[test]
    fn truetype_rgba_text_takes_its_shape_color_then_its_codes_then_goes_back() {
        let text = "a\x03b\x01c\x06d";
        let label = DrawShape { color: 0xff33_2211, ..text_shape(coordinates::SCREEN, 0, 0, text, 0) };
        let mut rgba = DrawList { sharp: true, ..list(vec![label], text, false) };
        rgba.text_colors = [0; TEXT_COLORS];
        rgba.text_colors[3] = 0xff00_00ff;
        let (palette, font) = game_colors();
        let colors: Vec<u32> = truetype(&rgba, &VIEW).quads.iter().map(|quad| quad[0].rgba).collect();
        assert_eq!(colors, [0xff33_2211, 0xff00_00ff, 0xff33_2211, palette[usize::from(font[usize::from(COLOR_ROWS[6])][1])]]);
        let plain = DrawList { shapes: vec![text_shape(coordinates::SCREEN, 0, 0, text, 0)], ..rgba };
        assert_eq!(truetype(&plain, &VIEW).quads[0][0].rgba, palette[usize::from(font[0][1])], "color 0 shows in the game's color");
    }

    #[test]
    fn the_canvas_comes_first_and_wide_characters_go_to_the_truetype_font() {
        let (palette, font) = game_colors();
        let fonts = bitmap_fonts();
        let text = "A\u{d55c}";
        let shapes = vec![shape(shape_kind::BOX, coordinates::SCREEN, [1, 1, 3, 3, 0, 0], true), text_shape(coordinates::SCREEN, 5, 4, text, 0)];
        let mut boxes = list(shapes, text, true);
        boxes.shapes[0].color = 9;
        let mut picture = Picture::default();
        let game = GameColors { palette: &palette, font: &font };
        picture.draw(scene(1), &VIEW, game, Some(&fonts), &[Arc::new(boxes)], &mut Fixed);
        let canvas = picture.canvas.as_ref().unwrap();
        assert_eq!((canvas.get(1, 1), canvas.get(5, 4)), (Some(palette[9]), Some(palette[1])));
        let runs: Vec<_> = picture.mesh.runs.iter().map(|run| (run.ink, run.quads)).collect();
        assert_eq!(runs, [(Ink::Canvas, 1), (Ink::Glyphs { font: 0, page: 1 }, 1)]);
        assert_eq!(corners(&picture.mesh.quads[1])[0], (5.0, 2.0));
        assert_eq!(picture.pending, Some(Rect { left: 0, top: 0, right: 16, bottom: 8 }));
        picture.pending = None;
        let moved = list(vec![shape(shape_kind::DOT, coordinates::SCREEN, [10, 6, 0, 0, 0, 0], false)], "", true);
        picture.draw(scene(2), &VIEW, game, Some(&fonts), &[Arc::new(moved)], &mut Fixed);
        assert_eq!(picture.pending, Some(Rect { left: 1, top: 1, right: 11, bottom: 7 }));
        assert_eq!(picture.canvas.as_ref().unwrap().get(1, 1), Some(0));
    }

    #[test]
    fn a_canvas_back_at_an_earlier_size_uploads_all_of_it() {
        let (palette, font) = game_colors();
        let game = GameColors { palette: &palette, font: &font };
        let dot = |x| Arc::new(list(vec![shape(shape_kind::DOT, coordinates::SCREEN, [x, 1, 0, 0, 0, 0], false)], "", true));
        let mut picture = Picture::default();
        picture.draw(scene(1), &VIEW, game, None, &[dot(2)], &mut Fixed);
        picture.pending = None;
        picture.draw(Scene { width: 12, ..scene(2) }, &VIEW, game, None, &[], &mut Fixed);
        picture.draw(scene(3), &VIEW, game, None, &[dot(9)], &mut Fixed);
        assert_eq!(picture.pending, Some(Rect { left: 0, top: 0, right: 16, bottom: 8 }));
    }

    #[test]
    fn without_bitmap_fonts_all_text_takes_the_truetype_font() {
        let (palette, font) = game_colors();
        let text = "A";
        let mut picture = Picture::default();
        let label = list(vec![text_shape(coordinates::SCREEN, 5, 4, text, 0)], text, true);
        let game = GameColors { palette: &palette, font: &font };
        picture.draw(scene(1), &VIEW, game, None, &[Arc::new(label)], &mut Fixed);
        assert_eq!(picture.canvas.as_ref().unwrap().dirty(), None);
        let runs: Vec<_> = picture.mesh.runs.iter().map(|run| (run.ink, run.quads)).collect();
        assert_eq!(runs, [(Ink::Glyphs { font: 0, page: 0 }, 1)]);
        assert_eq!(picture.mesh.quads[0][0].rgba, palette[1]);
    }

    struct NotReady;

    impl Glyphs for NotReady {
        fn glyph(&mut self, _font: usize, _character: char) -> Option<Glyph> {
            None
        }
        fn atlas_size(&self) -> f32 {
            1000.0
        }
        fn pixel_scale(&mut self, _font: usize) -> f32 {
            2.0
        }
        fn line_height(&mut self, _font: usize) -> f32 {
            10.0
        }
    }

    #[test]
    fn truetype_text_appears_when_its_glyphs_become_ready_without_a_new_scene() {
        let (palette, font) = game_colors();
        let fonts = bitmap_fonts();
        let text = "\u{d55c}";
        let label = list(vec![text_shape(coordinates::SCREEN, 5, 4, text, 0)], text, true);
        let mut picture = Picture::default();
        let game = GameColors { palette: &palette, font: &font };
        picture.draw(scene(1), &VIEW, game, Some(&fonts), &[Arc::new(label)], &mut NotReady);
        assert!(picture.mesh.quads.is_empty());
        assert!(!picture.blank());
        picture.compose(&VIEW, game, &mut Fixed);
        assert_eq!(picture.mesh.quads.len(), 1);
    }

    #[test]
    fn bitmap_text_after_a_wide_character_without_a_width_moves_once_the_width_is_there() {
        let (palette, font) = game_colors();
        let fonts = bitmap_fonts();
        let text = "\u{d55c}A";
        let label = Arc::new(list(vec![text_shape(coordinates::SCREEN, 5, 4, text, 0)], text, true));
        let mut picture = Picture::default();
        let game = GameColors { palette: &palette, font: &font };
        picture.draw(scene(1), &VIEW, game, Some(&fonts), &[Arc::clone(&label)], &mut NotReady);
        assert_eq!(picture.canvas.as_ref().unwrap().get(5, 4), Some(palette[1]));
        assert!(!picture.arrived(&mut NotReady));
        assert!(picture.arrived(&mut Fixed));
        picture.draw(scene(1), &VIEW, game, Some(&fonts), &[label], &mut Fixed);
        let canvas = picture.canvas.as_ref().unwrap();
        assert_eq!((canvas.get(5, 4), canvas.get(13, 4)), (Some(0), Some(palette[1])));
        assert!(!picture.arrived(&mut Fixed));
    }

    #[test]
    fn a_drawn_canvas_is_kept_until_the_scene_or_a_palette_color_it_uses_changes() {
        let (palette, font) = game_colors();
        let mut dot = list(vec![shape(shape_kind::DOT, coordinates::SCREEN, [1, 1, 0, 0, 0, 0], false)], "", true);
        dot.shapes[0].color = 7;
        let mut picture = Picture::default();
        assert!(!picture.shows(&scene(1), &palette));
        let game = GameColors { palette: &palette, font: &font };
        picture.draw(scene(1), &VIEW, game, None, &[Arc::new(dot)], &mut Fixed);
        assert!(picture.shows(&scene(1), &palette));
        assert!(!picture.shows(&scene(2), &palette));
        assert!(!picture.shows(&Scene { map: Some(((0, 0), 1.0f32.to_bits())), ..scene(1) }, &palette));
        let mut cycled = palette;
        cycled[8] = 0;
        assert!(picture.shows(&scene(1), &cycled));
        cycled[7] = 0;
        assert!(!picture.shows(&scene(1), &cycled));
    }

    #[test]
    fn truetype_text_follows_its_control_codes() {
        let text = ["a", "\x06b", "\x01c", "\n\x0fd", "\x0be", "\x01\u{d55c}"].concat();
        let mesh = fallback(vec![text_shape(coordinates::SCREEN, 100, 50, &text, 0)], &text);
        let glyphs: Vec<_> = mesh.quads.iter().map(|quad| (corners(quad)[0], quad[0].rgba, quad[0].u, quad[2].v)).collect();
        assert_eq!(
            glyphs,
            vec![
                ((99.0, 48.0), GAME_TEXT, 0.1, 0.224),
                ((107.0, 48.0), 6, 0.1, 0.224),
                ((115.0, 48.0), GAME_TEXT, 0.1, 0.224),
                ((99.0, 58.0), 15, 0.1, 0.224),
                ((107.0, 58.0), 0xff00_0000, 0.1, 0.224),
                ((115.0, 58.0), GAME_TEXT, 0.1, 0.224),
            ]
        );
        assert_eq!(
            mesh.runs,
            vec![
                Run { ink: Ink::Glyphs { font: 0, page: 0 }, place: Depth::Console, first: 0, quads: 5 },
                Run { ink: Ink::Glyphs { font: 0, page: 1 }, place: Depth::Console, first: 5, quads: 1 },
            ]
        );
    }

    #[test]
    fn truetype_text_moves_with_its_coordinates_and_aligns_across_the_screen_by_its_whole_width() {
        let text = "\x12ab\nabcd";
        let center_text = "\x13ab";
        let tabbed = "\tx";
        let x_at = text.len() + center_text.len();
        let shapes = vec![
            text_shape(coordinates::SCREEN, 0, 0, text, 0),
            text_shape(coordinates::SCREEN, 0, 0, center_text, text.len()),
            text_shape(coordinates::MAP, 101, 201, "x", x_at),
            text_shape(coordinates::MOUSE, 1, 1, "x", x_at),
            text_shape(coordinates::SCREEN, 0, 0, tabbed, x_at + 1),
        ];
        let mesh = fallback(shapes, &format!("{text}{center_text}x{tabbed}"));
        let x: Vec<f32> = mesh.quads.iter().map(|quad| corners(quad)[0].0).collect();
        assert_eq!(x, vec![591.0, 599.0, -1.0, 7.0, 15.0, 23.0, 311.0, 319.0, 0.0, 10.0, 31.0]);
    }

    #[test]
    fn truetype_map_text_starts_where_the_zoomed_map_puts_it() {
        let shapes = vec![
            text_shape(coordinates::MAP, 103, 203, "x", 0),
            text_shape(coordinates::SCREEN, 1, 1, "x", 0),
            text_shape(coordinates::MOUSE, 1, 1, "x", 0),
        ];
        let list = list(shapes, "x", false);
        let at = |zoom: f32| {
            let view = View { place: bitmap::View { zoom, ..VIEW.place }, ..VIEW };
            truetype(&list, &view).quads.iter().map(|quad| corners(quad)[0]).collect::<Vec<_>>()
        };
        assert_eq!(at(1.0), [(2.0, 1.0), (0.0, -1.0), (10.0, 19.0)]);
        assert_eq!(at(2.0), [(5.0, 4.0), (0.0, -1.0), (10.0, 19.0)]);
        assert_eq!(at(0.5), [(1.0, 0.0), (0.0, -1.0), (10.0, 19.0)]);
    }

    /// Where the pen stands after `text` in the window pixels of a list on the screen's corner: the text drawn with one more
    /// character after it, whose quad starts one bearing before the pen.
    fn pen_after(text: &str, sharp: bool) -> f64 {
        let marked = format!("{text}x");
        let list = DrawList { sharp, ..list(vec![text_shape(coordinates::SCREEN, 0, 0, &marked, 0)], &marked, false) };
        let mesh = truetype(&list, &VIEW);
        let unit = Space { view: &VIEW, sharp, text: &[], pixels: 0 }.unit().0;
        let width = Space { view: &VIEW, sharp, text: &[], pixels: 0 }.size().0;
        f64::from(mesh.quads.last().unwrap()[0].x) * width + unit
    }

    #[test]
    fn truetype_text_measures_the_pen_travel_it_draws_with() {
        for text in ["a", "abc", "a\tb", "\x06a\x01b\x0b\x14c", "a\u{d55c}b", "\ta\t"] {
            let game = text_extent(text, 0, (1.0, 1.0), &mut Fixed);
            assert_eq!((round(game.0), game.1), (round(pen_after(text, false)), 10.0), "{text:?}");
            let unit = Space { view: &VIEW, sharp: true, text: &[], pixels: 0 }.unit();
            assert_eq!(unit, (3.0, 3.0));
            let render = text_extent(text, 0, unit, &mut Fixed);
            assert_eq!((round(render.0), render.1), (round(pen_after(text, true)), 30.0), "{text:?}");
        }
        assert_eq!(text_extent("", 0, (1.0, 1.0), &mut Fixed), (0.0, 10.0));
    }

    #[test]
    fn truetype_text_measures_its_widest_line_and_its_lines() {
        let extent = |text: &str| text_extent(text, 0, (1.0, 1.0), &mut Fixed);
        assert_eq!(extent("ab\nabcd\nabc"), (32.0, 30.0));
        assert_eq!(extent("a\n\n"), (8.0, 30.0));
        assert_eq!(extent("a\tb\nabc"), (48.0, 20.0));
        assert_eq!(text_extent("a\tb\nabc", 0, (2.0, 1.5), &mut Fixed), (96.0, 30.0));
    }

    #[test]
    fn a_list_with_bitmap_fonts_measures_the_canvas_pen_and_sends_wide_characters_to_the_truetype_font() {
        let fonts = bitmap_fonts();
        let bitmap = |text: &str| measure(text.as_bytes(), 0, (1.0, 1.0), Some(&fonts[0]), &mut Fixed);
        assert_eq!(bitmap("AA\nA"), (2.0, 10.0));
        assert_eq!(bitmap("A\u{d55c}"), (9.0, 5.0));
        assert_eq!(bitmap("\x06A\x12"), (1.0, 5.0));
        assert_eq!(measure(b"AA\nA", 0, (1.0, 1.0), None, &mut Fixed), (16.0, 20.0));
    }

    #[test]
    fn a_text_shape_outside_the_text_is_refused() {
        let mut text_shape = shape(shape_kind::TEXT, coordinates::SCREEN, [0; 6], false);
        text_shape.data_offset = 2;
        text_shape.data_len = 2;
        assert!(set(1, &[text_shape], b"abc", &[], false, false, &[0; TEXT_COLORS]).is_err());
        assert!(shapes_of(1).is_empty());
        text_shape.data_offset = 1;
        assert!(set(1, &[text_shape], b"abc", &[], false, false, &[0; TEXT_COLORS]).is_ok());
        assert_eq!(shapes_of(1), vec![text_shape]);
        assert!(set(1, &[], b"", &[], false, false, &[0; TEXT_COLORS]).is_ok());
        assert!(shapes_of(1).is_empty());
        remove(1);
    }

    #[test]
    fn an_image_shape_needs_its_pixels_and_a_matching_size() {
        let pixels = [7u8; 24];
        let mut image = shape(shape_kind::IMAGE, coordinates::SCREEN, [0, 0, 4, 4, 3, 2], false);
        image.data_len = 24;
        assert_eq!(set(2, &[image], b"", &pixels, false, false, &[0; TEXT_COLORS]), Ok(()));
        assert_eq!(shapes_of(2), vec![image]);
        let refused = |image: DrawShape, pixels: &[u8]| set(2, &[image], b"", pixels, false, false, &[0; TEXT_COLORS]);
        assert_eq!(refused(image, &pixels[..23]), Err(DrawError::PixelsOutside));
        assert_eq!(refused(DrawShape { data_offset: 1, ..image }, &pixels), Err(DrawError::PixelsOutside));
        assert_eq!(refused(DrawShape { data_offset: u32::MAX, ..image }, &pixels), Err(DrawError::PixelsOutside));
        assert_eq!(refused(DrawShape { data_len: 20, ..image }, &pixels), Err(DrawError::ImageSize));
        assert_eq!(refused(DrawShape { extra1: 0, ..image }, &pixels), Err(DrawError::ImageSize));
        assert_eq!(refused(DrawShape { extra2: -2, extra1: -3, ..image }, &pixels), Err(DrawError::ImageSize));
        assert_eq!(shapes_of(2), vec![image]);
        remove(2);
    }

    fn shapes_of(owner: usize) -> Vec<DrawShape> {
        let lists = lock(&LISTS);
        lists.iter().find(|(key, _)| *key == owner).map(|(_, list)| list.shapes.clone()).unwrap_or_default()
    }

    #[test]
    fn each_session_replaces_only_its_own_list_and_closing_drops_it() {
        let dot = shape(shape_kind::DOT, coordinates::SCREEN, [1, 1, 0, 0, 0, 0], false);
        let other = shape(shape_kind::DOT, coordinates::SCREEN, [2, 2, 0, 0, 0, 0], false);
        set(20, &[dot], b"", &[], true, false, &[0; TEXT_COLORS]).unwrap();
        set(21, &[other, other], b"", &[], false, false, &[0; TEXT_COLORS]).unwrap();
        assert_eq!((shapes_of(20).len(), shapes_of(21).len()), (1, 2));
        set(20, &[other], b"", &[], true, false, &[0; TEXT_COLORS]).unwrap();
        assert_eq!((shapes_of(20), shapes_of(21).len()), (vec![other], 2));
        remove(20);
        assert_eq!((shapes_of(20).len(), shapes_of(21).len()), (0, 2));
        remove(21);
        assert!(shapes_of(21).is_empty());
    }

    fn top_filter() -> Option<Filter> {
        FILTERS.top()
    }

    #[test]
    fn the_last_filter_set_shows_and_closing_a_session_drops_its_own() {
        set_filter(30, filter_kind::TINT, 0.5, &[1.0, 0.0, 0.0, 1.0]);
        set_filter(31, filter_kind::SCANLINE, 2.0, &[]);
        assert_eq!(top_filter().map(|filter| (filter.kind, filter.strength)), Some((filter_kind::SCANLINE, 1.0)));
        clear_filter(31);
        assert_eq!(top_filter().map(|filter| filter.kind), Some(filter_kind::TINT));
        set_filter(30, filter_kind::VIGNETTE, 0.0, &[]);
        assert!(top_filter().is_none());
        assert!(!FILTERED.load(Ordering::Acquire));
        set_filter(30, filter_kind::TINT, 0.5, &[f32::NAN, 1.0, 0.0, 1.0]);
        let shown = top_filter();
        assert_eq!(shown, top_filter(), "a filter with a NaN param is never the one already shown");
        assert_eq!(shown.map(|filter| filter.params), Some([0.0, 1.0, 0.0, 1.0]));
        clear_filter(30);
    }

    #[test]
    fn filters_make_their_pattern() {
        let filter = |kind, strength, params| Filter { kind, strength, params };
        let tint = filter(filter_kind::TINT, 0.5, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(filter_pixels(&tint, filter_size(tint.kind, 1080)), vec![0x8000_00ff]);
        let black = filter(filter_kind::TINT, 1.0, [0.0; FILTER_PARAMS]);
        assert_eq!(filter_pixels(&black, (1, 1)), vec![0xff00_0000]);
        let lines = filter(filter_kind::SCANLINE, 1.0, [0.0; FILTER_PARAMS]);
        assert_eq!(filter_size(lines.kind, 1080), (1, 1080));
        assert_eq!(filter_pixels(&lines, (1, 4)), vec![0, 0xff00_0000, 0, 0xff00_0000]);
        let vignette = filter(filter_kind::VIGNETTE, 1.0, [0.0; FILTER_PARAMS]);
        let size = filter_size(vignette.kind, 1080);
        let pixels = filter_pixels(&vignette, size);
        let alpha = |x: usize, y: usize| pixels[y * size.0 + x] >> 24;
        assert_eq!(alpha(size.0 / 2, size.1 / 2), 0);
        assert!(alpha(0, 0) > 200 && alpha(0, 0) > alpha(size.0 / 4, size.1 / 4));
    }

    const INK: u32 = 0x8033_6699;
    /// The game's default text color in [`game_colors`].
    const GAME_TEXT: u32 = 0xff01_0101;
    const WHITE_UV: f32 = 2.0 / 64.0;

    fn sharp(shapes: Vec<DrawShape>) -> DrawList {
        DrawList { sharp: true, ..list(shapes, "", false) }
    }

    fn inked(kind: u8, coordinates: u8, points: [i32; 6], solid: bool, stroke: i32) -> DrawShape {
        DrawShape { color: INK, stroke, ..shape(kind, coordinates, points, solid) }
    }

    fn sprite(image: u32, corners: [i32; 4], source: [i32; 4]) -> DrawShape {
        let [x1, y1, x2, y2] = corners;
        let [source_x, source_y, source_width, source_height] = source;
        DrawShape {
            kind: shape_kind::SPRITE,
            coordinates: coordinates::SCREEN,
            x1,
            y1,
            x2,
            y2,
            image,
            source_x,
            source_y,
            source_width,
            source_height,
            color: INK,
            ..DrawShape::default()
        }
    }

    fn image_of(width: usize, height: usize, seed: u8) -> Arc<Image> {
        let pixels: Vec<u8> = (0..width * height * 4).map(|at| (at as u8).wrapping_mul(7).wrapping_add(seed)).collect();
        Arc::new(Image { width, height, bytes: Arc::new(pixels), offset: 0, look: Look::default() })
    }

    fn pixel_of(image: &Image, x: usize, y: usize) -> u32 {
        let at = (y * image.width + x) * 4;
        u32::from_le_bytes(image.pixels()[at..at + 4].try_into().unwrap())
    }

    fn atlas_of(entries: Vec<((usize, ImageKey), Arc<Image>)>) -> Atlas {
        let mut atlas = Atlas::default();
        atlas.follow(&Images { version: 1, entries, ..Images::default() });
        atlas
    }

    fn quads_of(list: &DrawList, view: &View, atlas: &Atlas) -> Mesh {
        let (palette, font) = game_colors();
        let used = Cell::new([0; 4]);
        let colors = Colors::new(list, GameColors { palette: &palette, font: &font }, &used);
        let mut mesh = Mesh::default();
        mesh.quads(list, view, &colors, atlas, &mut LetterPages::default(), &mut Texts::default());
        mesh
    }

    fn drawn(shapes: Vec<DrawShape>) -> Mesh {
        quads_of(&sharp(shapes), &VIEW, &atlas_of(vec![]))
    }

    fn round(value: f64) -> f64 {
        (value * 100.0).round() / 100.0
    }

    fn window(quad: &[Vertex; 4]) -> [(f64, f64); 4] {
        quad.each_ref().map(|vertex| (round(f64::from(vertex.x) * 1920.0), round((1.0 - f64::from(vertex.y)) * 1440.0)))
    }

    /// Left, top, right and bottom in window pixels.
    fn bounds(quad: &[Vertex; 4]) -> (f64, f64, f64, f64) {
        let corners = window(quad);
        let low = |pick: fn(&(f64, f64)) -> f64| corners.iter().map(pick).fold(f64::MAX, f64::min);
        let high = |pick: fn(&(f64, f64)) -> f64| corners.iter().map(pick).fold(f64::MIN, f64::max);
        (low(|p| p.0), low(|p| p.1), high(|p| p.0), high(|p| p.1))
    }

    fn uv(quad: &[Vertex; 4]) -> [(f32, f32); 4] {
        quad.each_ref().map(|vertex| (vertex.u, vertex.v))
    }

    #[test]
    fn a_sharp_filled_box_is_one_quad_of_window_pixels_in_the_atlas_white() {
        let box_quads = |corners: [i32; 4]| {
            drawn(vec![inked(shape_kind::BOX, coordinates::SCREEN, [corners[0], corners[1], corners[2], corners[3], 0, 0], true, 0)])
        };
        for corners in [[10, 20, 50, 40], [50, 40, 10, 20]] {
            let mesh = box_quads(corners);
            assert_eq!(mesh.quads.len(), 1);
            assert_eq!(window(&mesh.quads[0]), [(10.0, 20.0), (50.0, 20.0), (50.0, 40.0), (10.0, 40.0)]);
            assert!(mesh.quads[0].iter().all(|vertex| vertex.rgba == INK));
            assert_eq!(uv(&mesh.quads[0]), [(WHITE_UV, WHITE_UV); 4]);
            assert_eq!(mesh.runs, [Run { ink: Ink::Atlas { page: 0 }, place: Depth::Console, first: 0, quads: 1 }]);
        }
    }

    #[test]
    fn a_sharp_box_outline_is_four_quads_that_do_not_overlap_and_a_thin_one_is_filled() {
        let frame = |corners: [i32; 4], stroke| {
            let mesh =
                drawn(vec![inked(shape_kind::BOX, coordinates::SCREEN, [corners[0], corners[1], corners[2], corners[3], 0, 0], false, stroke)]);
            mesh.quads.iter().map(bounds).collect::<Vec<_>>()
        };
        let sorted = |mut quads: Vec<(f64, f64, f64, f64)>| {
            quads.sort_by(|a, b| a.partial_cmp(b).unwrap());
            quads
        };
        let ring = sorted(frame([10, 20, 110, 70], 4));
        assert_eq!(ring, sorted(vec![(10.0, 20.0, 110.0, 24.0), (10.0, 66.0, 110.0, 70.0), (10.0, 24.0, 14.0, 66.0), (106.0, 24.0, 110.0, 66.0)]));
        let area: f64 = ring.iter().map(|(l, t, r, b)| (r - l) * (b - t)).sum();
        assert_eq!(area, 100.0 * 50.0 - 92.0 * 42.0);
        for (index, a) in ring.iter().enumerate() {
            for b in &ring[index + 1..] {
                assert!(a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1, "{a:?} overlaps {b:?}");
            }
        }
        assert_eq!(frame([10, 20, 110, 70], 0), frame([10, 20, 110, 70], 1));
        assert_eq!(sorted(frame([10, 20, 110, 70], 1))[0], (10.0, 20.0, 110.0, 21.0));
        assert_eq!(frame([10, 20, 18, 70], 4), [(10.0, 20.0, 18.0, 70.0)]);
        assert_eq!(frame([10, 20, 19, 70], 4).len(), 4);
    }

    #[test]
    fn a_sharp_dot_is_one_window_pixel() {
        let mesh = drawn(vec![inked(shape_kind::DOT, coordinates::SCREEN, [7, 9, 0, 0, 0, 0], false, 0)]);
        assert_eq!(mesh.quads.iter().map(bounds).collect::<Vec<_>>(), [(7.0, 9.0, 8.0, 10.0)]);
    }

    #[test]
    fn a_sharp_line_is_as_wide_as_its_stroke_and_covers_both_end_pixels() {
        let line = |points: [i32; 4], stroke| {
            let mesh = drawn(vec![inked(shape_kind::LINE, coordinates::SCREEN, [points[0], points[1], points[2], points[3], 0, 0], false, stroke)]);
            assert_eq!(mesh.quads.len(), 1);
            mesh.quads[0]
        };
        assert_eq!(bounds(&line([10, 20, 50, 20], 0)), (10.0, 20.0, 51.0, 21.0));
        assert_eq!(bounds(&line([10, 20, 50, 20], 3)), (9.0, 19.0, 52.0, 22.0));
        assert_eq!(bounds(&line([5, 5, 5, 30], 1)), (5.0, 5.0, 6.0, 31.0));
        assert_eq!(bounds(&line([50, 20, 10, 20], 1)), (10.0, 20.0, 51.0, 21.0));
        let slanted = window(&line([0, 0, 10, 10], 2));
        let distance = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
        assert!((distance(slanted[0], slanted[3]) - 2.0).abs() < 0.02);
        assert!((distance(slanted[0], slanted[1]) - (200.0f64.sqrt() + 2.0)).abs() < 0.02);
        assert!((distance(slanted[0], slanted[2]) - distance(slanted[1], slanted[3])).abs() < 0.05);
    }

    #[test]
    fn a_sharp_triangle_is_one_quad_filled_or_three_lines() {
        let triangle = |solid| drawn(vec![inked(shape_kind::TRIANGLE, coordinates::SCREEN, [0, 0, 40, 0, 0, 30], solid, 0)]);
        let filled = triangle(true);
        assert_eq!(filled.quads.len(), 1);
        assert_eq!(window(&filled.quads[0]), [(0.5, 0.5), (40.5, 0.5), (0.5, 30.5), (0.5, 30.5)]);
        assert!(filled.quads[0].iter().all(|vertex| vertex.rgba == INK));
        let outline = triangle(false);
        let outline: Vec<_> = outline.quads.iter().map(bounds).collect();
        assert_eq!(outline.len(), 3);
        assert_eq!((outline[0], outline[2]), ((0.0, 0.0, 41.0, 1.0), (0.0, 0.0, 1.0, 31.0)));
    }

    const CENTER: (f64, f64) = (900.5, 700.5);

    fn ellipse_quads(kind: u8, radii: (i32, i32), solid: bool, stroke: i32) -> Vec<[(f64, f64); 4]> {
        let shape = inked(kind, coordinates::SCREEN, [900, 700, 0, 0, radii.0, radii.1], solid, stroke);
        drawn(vec![shape]).quads.iter().map(window).collect()
    }

    fn at_center(point: (f64, f64)) -> bool {
        (point.0 - CENTER.0).hypot(point.1 - CENTER.1) < 0.02
    }

    fn on_ellipse(point: (f64, f64), radii: (f64, f64)) -> bool {
        let (x, y) = ((point.0 - CENTER.0) / radii.0, (point.1 - CENTER.1) / radii.1);
        (x * x + y * y - 1.0).abs() < 3e-3
    }

    #[test]
    fn a_sharp_filled_circle_is_fans_of_triangles_from_its_center_to_a_circle_around_it() {
        let quads = ellipse_quads(shape_kind::CIRCLE, (100, 0), true, 0);
        assert!(!quads.is_empty());
        for quad in &quads {
            assert!(at_center(quad[0]));
            assert!(quad[1..].iter().all(|&point| on_ellipse(point, (100.5, 100.5))), "{quad:?}");
        }
        assert!(ellipse_quads(shape_kind::CIRCLE, (400, 0), true, 0).len() > quads.len());
    }

    #[test]
    fn a_sharp_circle_outline_is_an_even_number_of_quads_between_two_circles() {
        let ring = ellipse_quads(shape_kind::CIRCLE, (100, 0), false, 10);
        assert!(!ring.is_empty() && ring.len().is_multiple_of(2));
        for quad in &ring {
            let outer = quad.iter().filter(|&&point| on_ellipse(point, (100.5, 100.5))).count();
            let inner = quad.iter().filter(|&&point| on_ellipse(point, (90.5, 90.5))).count();
            assert_eq!((outer, inner), (2, 2), "{quad:?}");
        }
        let large = ellipse_quads(shape_kind::CIRCLE, (400, 0), false, 10);
        assert!(large.len().is_multiple_of(2) && large.len() > ring.len());
    }

    #[test]
    fn a_sharp_ellipse_follows_its_two_radii_and_a_stroke_beyond_the_smaller_one_fills_it() {
        let fill = ellipse_quads(shape_kind::ELLIPSE, (80, 40), true, 0);
        for quad in &fill {
            assert!(at_center(quad[0]));
            assert!(quad[1..].iter().all(|&point| on_ellipse(point, (80.5, 40.5))), "{quad:?}");
        }
        let ring = ellipse_quads(shape_kind::ELLIPSE, (80, 40), false, 10);
        assert!(ring.len().is_multiple_of(2));
        for quad in &ring {
            let outer = quad.iter().filter(|&&point| on_ellipse(point, (80.5, 40.5))).count();
            let inner = quad.iter().filter(|&&point| on_ellipse(point, (70.5, 30.5))).count();
            assert_eq!((outer, inner), (2, 2), "{quad:?}");
        }
        let thick = ellipse_quads(shape_kind::ELLIPSE, (80, 40), false, 41);
        assert_eq!(thick.len(), fill.len());
        assert!(thick.iter().all(|quad| at_center(quad[0])));
    }

    fn place_dot(view: &View, coordinates: u8, at: (i32, i32), anchor: (i32, i32)) -> (f64, f64) {
        let dot = DrawShape { anchor_x: anchor.0, anchor_y: anchor.1, ..inked(shape_kind::DOT, coordinates, [at.0, at.1, 0, 0, 0, 0], false, 0) };
        let mesh = quads_of(&sharp(vec![dot]), view, &atlas_of(vec![]));
        let (left, top, right, bottom) = bounds(&mesh.quads[0]);
        assert_eq!((right - left, bottom - top), (1.0, 1.0));
        (left, top)
    }

    #[test]
    fn sharp_coordinates_are_window_pixels_the_cursor_and_the_map_scaled_by_the_zoom() {
        let zoomed = View { place: bitmap::View { zoom: 2.0, ..VIEW.place }, ..VIEW };
        let moved = View { place: bitmap::View { map: (110, 190), mouse: (4, 5), zoom: 2.0 }, ..VIEW };
        let places = |view: &View| {
            [
                place_dot(view, coordinates::SCREEN, (7, 9), (0, 0)),
                place_dot(view, coordinates::MOUSE, (5, 6), (0, 0)),
                place_dot(view, coordinates::MAP, (130, 250), (0, 0)),
                place_dot(view, coordinates::MAP_ANCHOR, (4, 5), (110, 230)),
            ]
        };
        assert_eq!(places(&VIEW), [(7.0, 9.0), (35.0, 66.0), (90.0, 150.0), (34.0, 95.0)]);
        assert_eq!(places(&zoomed), [(7.0, 9.0), (35.0, 66.0), (180.0, 300.0), (64.0, 185.0)]);
        assert_eq!(places(&moved), [(7.0, 9.0), (17.0, 21.0), (120.0, 360.0), (4.0, 245.0)]);
    }

    #[test]
    fn a_sharp_map_radius_grows_with_the_zoom_and_the_others_do_not() {
        let zoomed = View { place: bitmap::View { zoom: 2.0, ..VIEW.place }, ..VIEW };
        let width = |view: &View, coordinates: u8| {
            let circle = inked(shape_kind::CIRCLE, coordinates, [300, 300, 0, 0, 10, 0], true, 0);
            let mesh = quads_of(&sharp(vec![circle]), view, &atlas_of(vec![]));
            let bounds: Vec<_> = mesh.quads.iter().map(bounds).collect();
            bounds.iter().map(|b| b.2).fold(f64::MIN, f64::max) - bounds.iter().map(|b| b.0).fold(f64::MAX, f64::min)
        };
        assert_eq!(width(&VIEW, coordinates::SCREEN), 21.0);
        assert_eq!(width(&zoomed, coordinates::SCREEN), 21.0);
        assert_eq!(width(&zoomed, coordinates::MOUSE), 21.0);
        assert_eq!(width(&VIEW, coordinates::MAP), 61.0);
        assert_eq!(width(&zoomed, coordinates::MAP), 121.0);
    }

    #[test]
    fn sprites_of_a_canvas_list_are_quads_in_game_pixels_between_the_canvas_and_its_glyphs() {
        let (palette, font) = game_colors();
        let game = GameColors { palette: &palette, font: &font };
        let fonts = bitmap_fonts();
        let text = "\u{d55c}";
        let mut flying = sprite(5, [10, 20, 30, 40], [0; 4]);
        flying.color = 3;
        let mut square = shape(shape_kind::BOX, coordinates::SCREEN, [1, 1, 3, 3, 0, 0], true);
        square.color = 9;
        let mixed = list(vec![flying, square, text_shape(coordinates::SCREEN, 5, 4, text, 0)], text, true);
        let mut picture = Picture { atlas: atlas_of(vec![((1, ImageKey::Set(5)), image_of(4, 2, 0))]), ..Picture::default() };
        picture.draw(scene(1), &VIEW, game, Some(&fonts), &[Arc::new(mixed)], &mut Fixed);
        let runs: Vec<_> = picture.mesh.runs.iter().map(|run| (run.ink, run.quads)).collect();
        assert_eq!(runs, [(Ink::Canvas, 1), (Ink::Atlas { page: 0 }, 1), (Ink::Glyphs { font: 0, page: 1 }, 1)]);
        assert_eq!(corners(&picture.mesh.quads[1]), [(10.0, 20.0), (30.0, 20.0), (30.0, 40.0), (10.0, 40.0)]);
        assert!(picture.mesh.quads[1].iter().all(|vertex| vertex.rgba == palette[3]));
        let canvas = picture.canvas.as_ref().unwrap();
        assert_eq!(canvas.get(1, 1), Some(palette[9]));
        assert_eq!(canvas.pixels().iter().filter(|&&pixel| pixel != 0).count(), 4);
    }

    #[test]
    fn a_canvas_list_with_only_sprites_leaves_the_canvas_empty_and_places_map_sprites_by_the_zoom() {
        let (palette, font) = game_colors();
        let game = GameColors { palette: &palette, font: &font };
        let on_map = DrawShape { coordinates: coordinates::MAP, ..sprite(5, [110, 205, 114, 207], [0; 4]) };
        let at = |zoom: f32| {
            let view = View { place: bitmap::View { zoom, ..VIEW.place }, ..VIEW };
            let mut picture = Picture { atlas: atlas_of(vec![((1, ImageKey::Set(5)), image_of(4, 2, 0))]), ..Picture::default() };
            picture.draw(scene(1), &view, game, None, &[Arc::new(list(vec![on_map], "", true))], &mut Fixed);
            assert_eq!(picture.canvas.as_ref().unwrap().dirty(), None);
            let runs: Vec<_> = picture.mesh.runs.iter().map(|run| (run.ink, run.quads)).collect();
            assert_eq!(runs, [(Ink::Atlas { page: 0 }, 1)]);
            corners(&picture.mesh.quads[0])
        };
        assert_eq!(at(1.0), [(10.0, 5.0), (14.0, 5.0), (14.0, 7.0), (10.0, 7.0)]);
        assert_eq!(at(2.0), [(20.0, 10.0), (28.0, 10.0), (28.0, 14.0), (20.0, 14.0)]);
    }

    #[test]
    fn a_sprite_samples_the_whole_image_or_the_source_part_of_it_inside_the_image() {
        let atlas = atlas_of(vec![((1, ImageKey::Set(5)), image_of(4, 2, 0))]);
        assert_eq!(atlas.place(1, ImageKey::Set(5)), Some(Place { page: 0, left: 5, top: 0, width: 4, height: 2 }));
        let sampled = |source: [i32; 4]| {
            let mesh = quads_of(&sharp(vec![sprite(5, [10, 20, 30, 40], source)]), &VIEW, &atlas);
            assert_eq!(mesh.quads.len(), 1);
            assert_eq!(window(&mesh.quads[0]), [(10.0, 20.0), (30.0, 20.0), (30.0, 40.0), (10.0, 40.0)]);
            assert!(mesh.quads[0].iter().all(|vertex| vertex.rgba == INK));
            uv(&mesh.quads[0])
        };
        let rect =
            |u0: f32, v0: f32, u1: f32, v1: f32| [(u0 / 64.0, v0 / 64.0), (u1 / 64.0, v0 / 64.0), (u1 / 64.0, v1 / 64.0), (u0 / 64.0, v1 / 64.0)];
        assert_eq!(sampled([0, 0, 0, 0]), rect(5.0, 0.0, 9.0, 2.0));
        assert_eq!(sampled([1, 0, 2, 1]), rect(6.0, 0.0, 8.0, 1.0));
        assert_eq!(sampled([-3, 0, 5, 5]), rect(5.0, 0.0, 7.0, 2.0));
        assert_eq!(sampled([2, 1, 10, 10]), rect(7.0, 1.0, 9.0, 2.0));
    }

    #[test]
    fn a_sprite_of_an_image_nobody_set_draws_nothing() {
        let atlas = atlas_of(vec![((1, ImageKey::Set(5)), image_of(4, 2, 0)), ((2, ImageKey::Set(9)), image_of(2, 2, 0))]);
        let mesh = quads_of(&sharp(vec![sprite(9, [10, 20, 30, 40], [0; 4]), sprite(6, [10, 20, 30, 40], [0; 4])]), &VIEW, &atlas);
        assert!(mesh.quads.is_empty() && mesh.runs.is_empty());
    }

    #[test]
    fn a_sharp_image_block_is_drawn_white_from_the_atlas_whatever_the_shape_color() {
        let pixels: Vec<u8> = (0..8).collect();
        let image = DrawShape {
            kind: shape_kind::IMAGE,
            color: INK,
            x1: 10,
            y1: 20,
            x2: 30,
            y2: 40,
            extra1: 2,
            extra2: 1,
            data_len: 8,
            ..DrawShape::default()
        };
        let list = DrawList { pixels: Arc::new(pixels), ..sharp(vec![image]) };
        let atlas = atlas_of(list.inline_keys().into_iter().map(|key| ((1, key), Arc::new(list.inline_image(key).unwrap()))).collect());
        let mesh = quads_of(&list, &VIEW, &atlas);
        assert_eq!(mesh.quads.len(), 1);
        assert_eq!(window(&mesh.quads[0]), [(10.0, 20.0), (30.0, 20.0), (30.0, 40.0), (10.0, 40.0)]);
        assert!(mesh.quads[0].iter().all(|vertex| vertex.rgba == u32::MAX));
        assert_eq!(uv(&mesh.quads[0]), [(5.0 / 64.0, 0.0), (7.0 / 64.0, 0.0), (7.0 / 64.0, 1.0 / 64.0), (5.0 / 64.0, 1.0 / 64.0)]);
    }

    fn entry(owner: usize, image: u32, width: usize, height: usize, seed: u8) -> ((usize, ImageKey), Arc<Image>) {
        ((owner, ImageKey::Set(image)), image_of(width, height, seed))
    }

    fn apart(a: &Place, b: &Place) -> bool {
        a.page != b.page || a.left + a.width < b.left || b.left + b.width < a.left || a.top + a.height < b.top || b.top + b.height < a.top
    }

    fn stored(atlas: &Atlas, key: (usize, ImageKey), image: &Image) -> bool {
        let place = atlas.place(key.0, key.1).unwrap();
        let canvas = &atlas.pages[place.page].canvas;
        (0..image.height).all(|y| (0..image.width).all(|x| canvas.get(place.left + x, place.top + y) == Some(pixel_of(image, x, y))))
    }

    #[test]
    fn atlas_images_sit_a_pixel_apart_clear_of_the_white_block_in_pages_of_whole_grid_cells() {
        let entries: Vec<_> =
            [(10, 10), (20, 6), (8, 12), (30, 3), (4, 4), (70, 9)].iter().enumerate().map(|(at, &(w, h))| entry(at, 1, w, h, at as u8)).collect();
        let atlas = atlas_of(entries.clone());
        let white = Place { page: 0, left: 0, top: 0, width: ATLAS_WHITE, height: ATLAS_WHITE };
        let places: Vec<_> = entries.iter().map(|(key, _)| atlas.place(key.0, key.1).unwrap()).collect();
        for (index, place) in places.iter().enumerate() {
            let (width, height) = atlas.page_size(place.page).unwrap();
            assert!(place.left + place.width <= width && place.top + place.height <= height);
            assert!(apart(place, &white), "{place:?}");
            for other in &places[index + 1..] {
                assert!(apart(place, other), "{place:?} {other:?}");
            }
        }
        assert!(atlas.pages.iter().all(|page| page.canvas.width() % ATLAS_GRID == 0 && page.canvas.height() % ATLAS_GRID == 0));
        assert_eq!(atlas.pages[0].canvas.get(0, 0), Some(u32::MAX));
        assert_eq!(atlas.pages[0].canvas.get(ATLAS_WHITE - 1, ATLAS_WHITE - 1), Some(u32::MAX));
        assert!(entries.iter().all(|(key, image)| stored(&atlas, *key, image)));
    }

    #[test]
    fn an_image_larger_than_a_page_has_a_page_of_its_own_and_a_full_page_starts_the_next() {
        let big = entry(2, 1, ATLAS_PAGE + 52, 10, 3);
        let atlas = atlas_of(vec![entry(1, 1, 10, 10, 1), big.clone()]);
        assert_eq!(atlas.place(2, ImageKey::Set(1)), Some(Place { page: 1, left: 0, top: 0, width: ATLAS_PAGE + 52, height: 10 }));
        assert_eq!(atlas.place(1, ImageKey::Set(1)).map(|place| place.page), Some(0));
        assert_eq!(atlas.page_size(1), Some((ATLAS_PAGE + 64, 64)));
        assert!(stored(&atlas, big.0, &big.1));
        let wide = |owner| entry(owner, 1, 1100, 1000, owner as u8);
        let full = atlas_of(vec![wide(1), wide(2), wide(3)]);
        let pages: Vec<_> = (1..=3).map(|owner| full.place(owner, ImageKey::Set(1)).unwrap()).collect();
        assert_eq!(pages.iter().map(|place| place.page).collect::<Vec<_>>(), [0, 0, 1]);
        assert_eq!(full.pages.len(), 2);
        assert!(apart(&pages[0], &pages[1]));
    }

    #[test]
    fn an_image_changed_only_in_its_pixels_is_written_in_place_and_only_its_rectangle_is_pending() {
        let small = entry(1, 1, 10, 10, 1);
        let big = entry(2, 1, ATLAS_PAGE + 52, 10, 2);
        let mut atlas = atlas_of(vec![small.clone(), big.clone()]);
        let before = [atlas.place(1, small.0 .1).unwrap(), atlas.place(2, big.0 .1).unwrap()];
        atlas.pages.iter_mut().for_each(|page| page.pending = None);
        let changed_big = image_of(ATLAS_PAGE + 52, 10, 90);
        atlas.follow(&Images { version: 2, entries: vec![small.clone(), (big.0, Arc::clone(&changed_big))], ..Images::default() });
        assert_eq!([atlas.place(1, small.0 .1).unwrap(), atlas.place(2, big.0 .1).unwrap()], before);
        assert_eq!(atlas.pages[0].pending, None);
        assert_eq!(atlas.pages[1].pending, Some(Rect { left: 0, top: 0, right: (ATLAS_PAGE + 52) as i32, bottom: 10 }));
        assert!(stored(&atlas, big.0, &changed_big));
        atlas.pages.iter_mut().for_each(|page| page.pending = None);
        let changed_small = image_of(10, 10, 50);
        atlas.follow(&Images { version: 3, entries: vec![(small.0, Arc::clone(&changed_small)), (big.0, changed_big)], ..Images::default() });
        let at = before[0];
        assert_eq!(
            atlas.pages[0].pending,
            Some(Rect { left: at.left as i32, top: at.top as i32, right: (at.left + 10) as i32, bottom: (at.top + 10) as i32 })
        );
        assert_eq!(atlas.pages[1].pending, None);
        assert!(stored(&atlas, small.0, &changed_small));
    }

    #[test]
    fn a_change_in_the_images_sizes_or_number_packs_all_of_them_anew() {
        let (first, second) = (entry(1, 1, 10, 10, 1), entry(2, 1, 20, 6, 2));
        let mut atlas = atlas_of(vec![first.clone(), second.clone()]);
        atlas.pages.iter_mut().for_each(|page| page.pending = None);
        let grown = entry(1, 1, 12, 10, 7);
        atlas.follow(&Images { version: 2, entries: vec![grown.clone(), second.clone()], ..Images::default() });
        assert_eq!(atlas.pages[0].pending, Some(Rect { left: 0, top: 0, right: 64, bottom: 64 }));
        assert!(stored(&atlas, grown.0, &grown.1) && stored(&atlas, second.0, &second.1));
        atlas.pages[0].pending = None;
        let added = entry(3, 4, 5, 5, 9);
        atlas.follow(&Images { version: 3, entries: vec![grown.clone(), second.clone(), added.clone()], ..Images::default() });
        assert_eq!(atlas.pages[0].pending, Some(Rect { left: 0, top: 0, right: 64, bottom: 64 }));
        assert!(stored(&atlas, added.0, &added.1) && stored(&atlas, grown.0, &grown.1) && stored(&atlas, second.0, &second.1));
        atlas.follow(&Images { version: 4, entries: vec![second.clone()], ..Images::default() });
        assert_eq!((atlas.place(1, grown.0 .1), atlas.place(3, added.0 .1)), (None, None));
        assert!(stored(&atlas, second.0, &second.1));
    }

    fn images_of(owner: usize) -> Vec<(ImageKey, Arc<Image>)> {
        lock(&IMAGES).entries.iter().filter(|((known, _), _)| *known == owner).map(|((_, key), image)| (*key, Arc::clone(image))).collect()
    }

    fn block_of(key: ImageKey) -> Option<(u32, i32, i32)> {
        match key {
            ImageKey::Inline { offset, width, height, .. } => Some((offset, width, height)),
            ImageKey::Set(_) => None,
        }
    }

    fn block(x: i32, offset: u32) -> DrawShape {
        DrawShape {
            kind: shape_kind::IMAGE,
            x1: x,
            y1: 0,
            x2: x + 4,
            y2: 2,
            extra1: 2,
            extra2: 1,
            data_offset: offset,
            data_len: 8,
            ..DrawShape::default()
        }
    }

    #[test]
    fn a_sharp_list_uploads_each_image_block_once_and_keeps_it_while_its_pixels_stay() {
        let owner = 40;
        let colors = [0; TEXT_COLORS];
        let pixels: Vec<u8> = (1..=8).collect();
        set(owner, &[block(0, 0)], b"", &pixels, false, true, &colors).unwrap();
        let first = images_of(owner);
        assert_eq!(first.len(), 1);
        assert!(matches!(first[0].0, ImageKey::Inline { offset: 0, width: 2, height: 1, .. }));
        assert_eq!((first[0].1.width, first[0].1.height, first[0].1.pixels()), (2, 1, &pixels[..]));
        set(owner, &[block(30, 0)], b"", &pixels, false, true, &colors).unwrap();
        assert!(Arc::ptr_eq(&images_of(owner)[0].1, &first[0].1));
        let version = lock(&IMAGES).version;
        let changed: Vec<u8> = (11..=18).collect();
        set(owner, &[block(30, 0)], b"", &changed, false, true, &colors).unwrap();
        let second = images_of(owner);
        assert!(!Arc::ptr_eq(&second[0].1, &first[0].1) && second[0].1.pixels() == changed);
        assert!(lock(&IMAGES).version > version);
        let both: Vec<u8> = (1..=16).collect();
        set(owner, &[block(0, 0), block(10, 8), block(20, 0)], b"", &both, false, true, &colors).unwrap();
        let keys: Vec<_> = images_of(owner).into_iter().map(|(key, _)| block_of(key)).collect();
        assert_eq!(keys, [Some((0, 2, 1)), Some((8, 2, 1))]);
        set(owner, &[], b"", &[], false, true, &colors).unwrap();
        assert!(images_of(owner).is_empty());
        remove(owner);
    }

    #[test]
    fn only_a_sharp_list_uploads_its_image_blocks_and_dropping_images_leaves_the_others() {
        let owner = 41;
        let colors = [0; TEXT_COLORS];
        let pixels: Vec<u8> = (1..=8).collect();
        set(owner, &[block(0, 0)], b"", &pixels, false, false, &colors).unwrap();
        assert!(images_of(owner).is_empty());
        set(owner, &[block(0, 0)], b"", &pixels, false, true, &colors).unwrap();
        set_image(owner, 3, 2, 1, Some(&pixels), 0).unwrap();
        set_image(owner, 4, 2, 1, Some(&pixels), 0).unwrap();
        assert_eq!(images_of(owner).len(), 3);
        set_image(owner, 3, 0, 0, None, 0).unwrap();
        let keys: Vec<_> = images_of(owner).into_iter().map(|(key, _)| (key, block_of(key))).collect();
        assert!(matches!(keys[..], [(ImageKey::Inline { .. }, Some((0, 2, 1))), (ImageKey::Set(4), None)]), "{keys:?}");
        remove_images(owner);
        assert!(images_of(owner).is_empty());
        remove(owner);
    }

    /// The prims of a picture where they show on the screen.
    fn absolute(picture: &Picture) -> Vec<Prim> {
        picture.prims.iter().zip(&picture.items).map(|(prim, item)| prim.moved(item.origin)).collect()
    }

    fn layered(lists: Vec<DrawList>, view: &View) -> Picture {
        let (palette, font) = game_colors();
        let mut picture = Picture { layered: true, ..Picture::default() };
        let lists: Vec<_> = lists.into_iter().map(Arc::new).collect();
        picture.draw(scene(1), view, GameColors { palette: &palette, font: &font }, None, &lists, &mut Fixed);
        picture
    }

    fn unit_color(rgba: u32) -> [f32; 4] {
        rgba.to_le_bytes().map(|channel| f32::from(channel) / 255.0)
    }

    #[test]
    fn render_shapes_become_prims_in_window_pixels_with_their_color_radius_and_feather() {
        let rounded = DrawShape { radius: 6, feather: 3, ..inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], true, 0) };
        let soft = DrawShape { feather: 1, ..inked(shape_kind::ELLIPSE, coordinates::SCREEN, [900, 700, 0, 0, 80, 40], false, 4) };
        let shapes = vec![
            rounded,
            inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], false, 2),
            soft,
            inked(shape_kind::LINE, coordinates::SCREEN, [10, 20, 50, 20, 0, 0], false, 3),
            inked(shape_kind::TRIANGLE, coordinates::SCREEN, [0, 0, 40, 0, 0, 30], false, 0),
            inked(shape_kind::TRIANGLE, coordinates::SCREEN, [0, 0, 40, 0, 0, 30], true, 0),
            inked(shape_kind::DOT, coordinates::SCREEN, [7, 9, 0, 0, 0, 0], false, 0),
            sprite(5, [10, 20, 30, 40], [1, 0, 2, 1]),
            sprite(6, [10, 20, 30, 40], [0; 4]),
        ];
        let color = unit_color(INK);
        let line = |from: [f32; 2], to: [f32; 2], width: f32| Prim::line(from, to, width, color);
        let (a, b, c) = ([0.5, 0.5], [40.5, 0.5], [0.5, 30.5]);
        let image = |id, source| Prim::image((1, ImageKey::Set(id)), source, [10.0, 20.0, 30.0, 40.0], color);
        assert_eq!(
            layered(vec![sharp(shapes)], &VIEW).prims,
            [
                Prim::round_rect([10.0, 20.0, 50.0, 40.0], 6.0, 0.0, 3.0, color),
                Prim::round_rect([10.0, 20.0, 50.0, 40.0], 0.0, 2.0, 0.0, color),
                Prim::ellipse([820.0, 660.0, 981.0, 741.0], 4.0, 1.0, color),
                line([10.5, 20.5], [50.5, 20.5], 3.0),
                line(a, b, 1.0),
                line(b, c, 1.0),
                line(c, a, 1.0),
                Prim::triangle([a, b, c], color),
                Prim::round_rect([7.0, 9.0, 8.0, 10.0], 0.0, 0.0, 0.0, color),
                image(5, Some([1.0, 0.0, 3.0, 1.0])),
                image(6, None),
            ]
        );
    }

    #[test]
    fn a_render_image_block_is_a_white_prim_of_its_pixels_and_map_lengths_follow_the_zoom() {
        let block = DrawShape {
            kind: shape_kind::IMAGE,
            color: INK,
            x1: 10,
            y1: 20,
            x2: 30,
            y2: 40,
            extra1: 2,
            extra2: 1,
            data_len: 8,
            ..DrawShape::default()
        };
        let rounded = DrawShape { radius: 4, ..inked(shape_kind::BOX, coordinates::MAP, [110, 210, 120, 220, 0, 0], true, 0) };
        let zoomed = View { place: bitmap::View { zoom: 2.0, ..VIEW.place }, ..VIEW };
        let list = DrawList { pixels: Arc::new((0..8).collect()), ..sharp(vec![block, rounded]) };
        let key = (1, ImageKey::Inline { pixels: 0, offset: 0, width: 2, height: 1 });
        assert_eq!(
            absolute(&layered(vec![list], &zoomed)),
            [
                Prim::image(key, None, [10.0, 20.0, 30.0, 40.0], [1.0; 4]),
                Prim::round_rect([60.0, 60.0, 120.0, 120.0], 24.0, 0.0, 0.0, unit_color(INK)),
            ]
        );
    }

    #[test]
    fn sprites_of_a_canvas_list_become_prims_stretched_from_game_to_window_pixels() {
        let mut flying = sprite(5, [10, 20, 30, 40], [0; 4]);
        flying.color = 3;
        let square = shape(shape_kind::BOX, coordinates::SCREEN, [1, 1, 3, 3, 0, 0], true);
        let picture = layered(vec![list(vec![flying, square], "", true)], &VIEW);
        let (palette, _) = game_colors();
        let color = unit_color(palette[3]);
        assert_eq!(picture.prims, [Prim::image((1, ImageKey::Set(5)), None, [30.0, 60.0, 90.0, 120.0], color)]);
        assert_eq!(picture.canvas.as_ref().unwrap().get(1, 1), Some(palette[0]));
    }

    #[test]
    fn the_layer_lies_between_the_canvas_and_the_text_and_the_atlas_takes_its_place_without_a_device() {
        let text = "ab";
        let label = DrawShape { color: INK, ..text_shape(coordinates::SCREEN, 5, 4, text, 0) };
        let shapes = vec![label, inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], true, 0)];
        let render = || DrawList { text: text.as_bytes().to_vec().into(), ..sharp(shapes.clone()) };
        let game = || list(vec![shape(shape_kind::DOT, coordinates::SCREEN, [1, 1, 0, 0, 0, 0], false)], "", true);
        let runs = |picture: &Picture| picture.mesh.runs.iter().map(|run| (run.ink, run.quads)).collect::<Vec<_>>();
        let glyphs = (Ink::Glyphs { font: 0, page: 0 }, 2);

        let with_device = layered(vec![game(), render()], &VIEW);
        assert_eq!(runs(&with_device), [(Ink::Canvas, 1), (Ink::Layer { sheet: 0 }, 1), glyphs]);
        assert_eq!(with_device.prims.len(), 1);
        let layer = with_device.mesh.quads[1];
        let round = |(x, y): (f32, f32)| ((x * 100.0).round() / 100.0, (y * 100.0).round() / 100.0);
        assert_eq!(
            (round(corners(&layer)[0]), round(corners(&layer)[2]), layer[2].u, layer[2].v),
            ((3.0, 6.33), (17.0, 13.67), 42.0 / 1920.0, 22.0 / 1440.0),
            "the box and its edge, from the top left of its sheet"
        );

        let (palette, font) = game_colors();
        let mut without = Picture { atlas: atlas_of(vec![]), ..Picture::default() };
        without.draw(scene(1), &VIEW, GameColors { palette: &palette, font: &font }, None, &[Arc::new(game()), Arc::new(render())], &mut Fixed);
        assert_eq!(runs(&without), [(Ink::Canvas, 1), (Ink::Atlas { page: 0 }, 1), glyphs]);
        assert!(without.prims.is_empty());

        let only_text = layered(vec![DrawList { text: text.as_bytes().to_vec().into(), ..sharp(vec![label]) }], &VIEW);
        assert_eq!(runs(&only_text), [glyphs]);
    }

    #[derive(Default)]
    struct Recorded {
        set: Vec<(usize, ImageKey)>,
        removed: Vec<(usize, ImageKey)>,
    }

    impl ImageSink for Recorded {
        fn set(&mut self, key: (usize, ImageKey), _image: &Arc<Image>) {
            self.set.push(key);
        }
        fn remove(&mut self, key: (usize, ImageKey)) {
            self.removed.push(key);
        }
    }

    #[test]
    fn the_device_gets_each_change_of_the_images_once_and_a_new_device_gets_them_all() {
        let (first, second, third) = (entry(1, 1, 2, 2, 0), entry(1, 2, 2, 2, 1), entry(2, 1, 2, 2, 2));
        let mut sent = Sent::default();
        let follow = |sent: &mut Sent, generation: u64, images: &Images| {
            let mut sink = Recorded::default();
            sent.follow(generation, images, &mut sink);
            (sink.set, sink.removed)
        };
        let images = Images { version: 1, entries: vec![first.clone(), second.clone()], ..Images::default() };
        assert_eq!(follow(&mut sent, 1, &images), (vec![first.0, second.0], vec![]));
        assert_eq!(follow(&mut sent, 1, &images), (vec![], vec![]));
        let changed = (second.0, image_of(2, 2, 9));
        let images = Images { version: 2, entries: vec![first.clone(), changed.clone(), third.clone()], ..Images::default() };
        assert_eq!(follow(&mut sent, 1, &images), (vec![second.0, third.0], vec![]));
        let images = Images { version: 3, entries: vec![changed.clone()], shared: vec![third.0] };
        assert_eq!(follow(&mut sent, 1, &images), (vec![], vec![first.0]), "a shared image stays on the device");
        assert_eq!(follow(&mut sent, 2, &images), (vec![second.0], vec![]));
    }

    #[test]
    fn setting_or_dropping_a_shared_image_makes_it_an_image_of_pixels_or_none() {
        let owner = 43;
        let key = |image| (owner, ImageKey::Set(image));
        lock(&IMAGES).shared.extend([key(1), key(2), key(3)]);
        set_image(owner, 1, 1, 1, Some(&[1, 2, 3, 4]), 0).unwrap();
        set_image(owner, 2, 0, 0, None, 0).unwrap();
        assert_eq!(lock(&IMAGES).shared.iter().filter(|(known, _)| *known == owner).collect::<Vec<_>>(), [&key(3)]);
        assert_eq!(images_of(owner).into_iter().map(|(image, _)| image).collect::<Vec<_>>(), [ImageKey::Set(1)]);
        remove_images(owner);
        assert!(lock(&IMAGES).shared.iter().all(|(known, _)| *known != owner) && images_of(owner).is_empty());
    }

    #[test]
    fn the_map_is_placed_again_only_for_shapes_the_canvas_draws() {
        let owner = 42;
        let colors = [0; TEXT_COLORS];
        let dot = |coordinates| shape(shape_kind::DOT, coordinates, [1, 1, 0, 0, 0, 0], false);
        let placed_by = |sharp: bool, shapes: &[DrawShape]| {
            set(owner, shapes, b"", &[], false, sharp, &colors).unwrap();
            PLACED.load(Ordering::Acquire)
        };
        let moving = [
            dot(coordinates::MAP),
            dot(coordinates::MAP_ANCHOR),
            dot(coordinates::MOUSE),
            DrawShape { coordinates: coordinates::MAP, ..sprite(1, [0, 0, 4, 4], [0; 4]) },
        ];
        assert_eq!(placed_by(true, &moving), 0);
        assert_eq!(placed_by(false, &moving[3..]), 0);
        assert_eq!(placed_by(false, &[dot(coordinates::SCREEN)]), 0);
        assert_eq!(placed_by(false, &moving[..1]), placed::MAP);
        assert_eq!(placed_by(false, &moving[1..2]), placed::MAP);
        assert_eq!(placed_by(false, &moving[2..3]), placed::MOUSE);
        assert_eq!(placed_by(false, &moving), placed::MAP | placed::MOUSE);
        remove(owner);
    }

    fn state(kind: u8, corners: [i32; 4], color: u32) -> DrawShape {
        let [x1, y1, x2, y2] = corners;
        DrawShape { kind, coordinates: coordinates::SCREEN, x1, y1, x2, y2, color, ..DrawShape::default() }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1e-4 * b.abs().max(1.0)
    }

    #[test]
    fn fades_turns_dashes_arcs_and_slices_become_prims_in_window_pixels() {
        let fade = DrawShape { color2: 0xff00_00ff, angle: 90.0, ..inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], true, 0) };
        let turned = DrawShape { rotation: 90.0, ..inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], true, 0) };
        let dashed_box = DrawShape { dash: 6, gap: 4, ..inked(shape_kind::BOX, coordinates::SCREEN, [0, 0, 100, 50, 0, 0], false, 2) };
        let pie = DrawShape { arc_start: 90.0, arc_sweep: -90.0, ..inked(shape_kind::CIRCLE, coordinates::SCREEN, [100, 100, 0, 0, 20, 0], true, 0) };
        let line = DrawShape { dash: 5, ..inked(shape_kind::LINE, coordinates::SCREEN, [0, 0, 100, 0, 0, 0], false, 1) };
        let sliced = DrawShape { slice: 4, rotation: 45.0, ..sprite(5, [10, 20, 30, 40], [0; 4]) };
        let image = DrawShape { color2: 0xff00_00ff, ..sprite(6, [0, 0, 8, 8], [0; 4]) };
        let prims = layered(vec![sharp(vec![fade, turned, dashed_box, pie, line, sliced, image])], &VIEW).prims;
        let color = unit_color(INK);
        let Prim::RoundRect { paint, .. } = prims[0] else { panic!("{:?}", prims[0]) };
        assert_eq!(paint, Paint { color, fade: [1.0, 0.0, 0.0, 1.0], ramp: [30.0, 20.0, 30.0, 40.0] });
        let Prim::RoundRect { turn, paint, .. } = prims[1] else { panic!("{:?}", prims[1]) };
        assert_eq!((turn, paint), (90f64.to_radians() as f32, Paint::solid(color)));
        let Prim::RoundRect { dash, stroke, .. } = prims[2] else { panic!("{:?}", prims[2]) };
        assert!(stroke == 2.0 && close(dash.period * 29.0, 292.0) && close(dash.on / dash.period, 0.6) && dash.phase == 0.0, "{dash:?}");
        assert_eq!(
            prims[3],
            Prim::Ellipse {
                rect: [80.0, 80.0, 121.0, 121.0],
                stroke: 0.0,
                feather: 0.0,
                arc: [0.0, 90f64.to_radians() as f32],
                paint: Paint::solid(color),
                dash: Dash::default()
            }
        );
        let Prim::Line { dash, .. } = prims[4] else { panic!("{:?}", prims[4]) };
        assert!(
            close(11.0 * dash.period - (dash.period - dash.on), 100.0) && close(dash.on * 2.0, dash.period),
            "a line starts and ends on a dash: {dash:?}"
        );
        let Prim::Image { turn, slice, .. } = prims[5] else { panic!("{:?}", prims[5]) };
        assert_eq!((turn, slice), (45f64.to_radians() as f32, [4.0, 4.0, 4.0]));
        assert_eq!(prims[6], Prim::image((1, ImageKey::Set(6)), None, [0.0, 0.0, 8.0, 8.0], color), "an image takes no fade");
    }

    #[test]
    fn on_the_map_a_slice_grows_with_the_zoom_and_a_dash_keeps_its_size() {
        let zoomed = View { place: bitmap::View { zoom: 2.0, ..VIEW.place }, ..VIEW };
        let on_map = |shape: DrawShape| DrawShape { coordinates: coordinates::MAP, ..shape };
        let sliced = on_map(DrawShape { slice: 4, ..sprite(5, [110, 210, 130, 230], [0; 4]) });
        let line = on_map(DrawShape { dash: 5, ..inked(shape_kind::LINE, coordinates::MAP, [100, 200, 150, 200, 0, 0], false, 1) });
        let render = absolute(&layered(vec![sharp(vec![sliced, line])], &zoomed));
        let Prim::Image { slice, .. } = render[0] else { panic!() };
        assert_eq!(slice, [4.0, 24.0, 24.0], "a map pixel is two game pixels at zoom 2, three window pixels each here");
        let Prim::Line { from, to, dash, .. } = render[1] else { panic!() };
        assert_eq!((from[0], to[0]), (0.5, 300.5));
        assert!(dash.on > 4.0 && dash.on < 6.0, "{dash:?}");
        let game = absolute(&layered(vec![list(vec![sliced], "", false)], &zoomed));
        let Prim::Image { slice, .. } = game[0] else { panic!() };
        assert_eq!(slice, [4.0, 24.0, 24.0], "a game list measures the same slice in game pixels");
    }

    #[test]
    fn a_window_of_another_size_lays_the_map_shapes_of_a_render_list_again() {
        let dot = inked(shape_kind::BOX, coordinates::MAP, [110, 220, 120, 230, 0, 0], true, 0);
        let (palette, font) = game_colors();
        let lists = [Arc::new(sharp(vec![dot]))];
        let mut picture = Picture { layered: true, ..Picture::default() };
        picture.draw(scene(1), &VIEW, GameColors { palette: &palette, font: &font }, None, &lists, &mut Fixed);
        let smaller = View { window: (1280.0, 960.0), ..VIEW };
        picture.draw(scene(2), &smaller, GameColors { palette: &palette, font: &font }, None, &lists, &mut Fixed);
        assert_eq!(absolute(&picture), absolute(&layered(vec![sharp(vec![dot])], &smaller)));
        assert_eq!(absolute(&picture)[0].bounds(), Some([19.0, 39.0, 41.0, 61.0]), "two window pixels a game pixel, and the edge's soft pixel");
    }

    #[test]
    fn a_clip_and_an_opacity_act_on_the_shapes_after_them_until_the_list_ends() {
        let dot = |x| inked(shape_kind::DOT, coordinates::SCREEN, [x, 0, 0, 0, 0, 0], false, 0);
        let clip = state(shape_kind::CLIP, [30, 40, 10, 20], 0);
        let half = state(shape_kind::OPACITY, [0; 4], 0x8000_0000);
        let unclip = state(shape_kind::CLIP, [5, 5, 5, 9], 0);
        let first = sharp(vec![dot(1), clip, half, dot(2), unclip, dot(3)]);
        let second = sharp(vec![clip, dot(4)]);
        let third = sharp(vec![dot(5)]);
        let prims = layered(vec![first, second, third], &VIEW).prims;
        let color = unit_color(INK);
        let faded = [color[0], color[1], color[2], color[3] * (128.0 / 255.0)];
        let at = |x: f32, color| Prim::round_rect([x, 0.0, x + 1.0, 1.0], 0.0, 0.0, 0.0, color);
        let area = Prim::Clip(Some([30.0, 40.0, 10.0, 20.0]));
        assert_eq!(
            prims,
            [at(1.0, color), area.clone(), at(2.0, faded), Prim::Clip(None), at(3.0, faded), area, at(4.0, color), Prim::Clip(None), at(5.0, color)]
        );
    }

    #[test]
    fn a_game_list_takes_its_clip_for_its_sprites_and_leaves_its_canvas_shapes() {
        let clip = state(shape_kind::CLIP, [0, 0, 10, 10], 0);
        let shapes = vec![clip, shape(shape_kind::BOX, coordinates::SCREEN, [1, 1, 3, 3, 0, 0], true), sprite(5, [10, 20, 30, 40], [0; 4])];
        let picture = layered(vec![list(shapes, "", true)], &VIEW);
        assert!(matches!(picture.prims[..], [Prim::Clip(Some([0.0, 0.0, 30.0, 30.0])), Prim::Image { .. }, Prim::Clip(None)]), "{:?}", picture.prims);
        let (palette, _) = game_colors();
        assert_eq!(picture.canvas.as_ref().unwrap().get(1, 1), Some(palette[0]));
    }

    #[test]
    fn render_text_is_cut_and_faded_by_the_state_before_it_and_game_text_only_when_placed() {
        let text = "ab";
        let label = DrawShape { color: 0xff11_2233, ..text_shape(coordinates::SCREEN, 0, 0, text, 0) };
        let clip = state(shape_kind::CLIP, [0, 0, 10, 10], 0);
        let half = state(shape_kind::OPACITY, [0; 4], 0x8000_0000);
        let with_text = |list: DrawList| DrawList { text: text.as_bytes().to_vec().into(), ..list };
        assert_eq!(truetype(&with_text(sharp(vec![label])), &VIEW).quads.len(), 2);
        let cut = truetype(&with_text(sharp(vec![clip, half, label])), &VIEW);
        assert_eq!(cut.quads.len(), 1);
        for corner in window(&cut.quads[0]) {
            assert!((0.0..=10.0).contains(&corner.0) && (0.0..=10.0).contains(&corner.1), "{corner:?}");
        }
        assert!(cut.quads[0].iter().all(|vertex| vertex.rgba == 0x8011_2233));
        let game = DrawList { sharp: false, ..with_text(sharp(vec![clip, half, label])) };
        let whole = truetype(&game, &VIEW);
        assert_eq!(whole.quads.len(), 2);
        assert!(whole.quads.iter().flatten().all(|vertex| vertex.rgba == 0xff11_2233));
        let placed = DrawShape { layer: 4, ..label };
        let game_placed = DrawList { sharp: false, ..with_text(sharp(vec![clip, half, placed, label])) };
        let mesh = truetype(&game_placed, &VIEW);
        let (cut, free) = mesh.quads.split_at(mesh.quads.len() - 2);
        let right = |quads: &[[Vertex; 4]]| quads.iter().flat_map(window).map(|corner| corner.0).fold(f64::MIN, f64::max);
        assert!(!cut.is_empty() && right(cut) < right(free), "the placed text, which the renderer draws, is cut");
        assert!(cut.iter().flatten().all(|vertex| vertex.rgba == 0x8011_2233));
        assert!(free.iter().flatten().all(|vertex| vertex.rgba == 0xff11_2233), "and the text after it in the canvas's place is not");
    }

    #[test]
    fn without_a_device_a_box_turns_a_sprite_slices_and_a_clip_cuts() {
        let turned = drawn(vec![DrawShape { rotation: 90.0, ..inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], true, 0) }]);
        assert_eq!(window(&turned.quads[0]), [(40.0, 10.0), (40.0, 50.0), (20.0, 50.0), (20.0, 10.0)]);

        let atlas = atlas_of(vec![((1, ImageKey::Set(5)), image_of(4, 2, 0))]);
        let sliced = quads_of(&sharp(vec![DrawShape { slice: 1, ..sprite(5, [10, 20, 30, 40], [0; 4]) }]), &VIEW, &atlas);
        assert_eq!(sliced.quads.len(), 9);
        assert_eq!(bounds(&sliced.quads[0]), (10.0, 20.0, 11.0, 21.0));
        assert_eq!(uv(&sliced.quads[0])[0], (5.0 / 64.0, 0.0));
        assert_eq!(uv(&sliced.quads[0])[2], (6.0 / 64.0, 1.0 / 64.0));
        assert_eq!(bounds(&sliced.quads[4]), (11.0, 21.0, 29.0, 39.0));
        assert_eq!(bounds(&sliced.quads[8]), (29.0, 39.0, 30.0, 40.0));

        let clip = state(shape_kind::CLIP, [15, 25, 25, 35], 0);
        let filled = inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], true, 0);
        let outside = inked(shape_kind::BOX, coordinates::SCREEN, [100, 100, 120, 120, 0, 0], true, 0);
        let triangle = inked(shape_kind::TRIANGLE, coordinates::SCREEN, [10, 20, 40, 20, 10, 50], true, 0);
        let cut = drawn(vec![clip, filled, outside, triangle]);
        assert!(cut.quads.len() >= 2);
        assert_eq!(bounds(&cut.quads[0]), (15.0, 25.0, 25.0, 35.0));
        assert!(cut.quads[0].iter().all(|vertex| vertex.u == WHITE_UV && vertex.rgba == INK));
        for corners in cut.quads[1..].iter().map(window) {
            assert!(corners.iter().all(|corner| (15.0..=25.0).contains(&corner.0) && (25.0..=35.0).contains(&corner.1)), "{corners:?}");
        }
    }

    #[test]
    fn without_a_device_fades_color_the_corners_an_opacity_fades_and_an_arc_keeps_its_reach() {
        let red_to_blue =
            DrawShape { color: 0xff00_00ff, color2: 0xffff_0000, ..shape(shape_kind::BOX, coordinates::SCREEN, [0, 0, 100, 50, 0, 0], true) };
        let faded = drawn(vec![red_to_blue]);
        assert_eq!(faded.quads[0].map(|vertex| vertex.rgba), [0xff00_00ff, 0xffff_0000, 0xffff_0000, 0xff00_00ff]);

        let half = state(shape_kind::OPACITY, [0; 4], 0x8000_0000);
        let dimmed = drawn(vec![half, inked(shape_kind::DOT, coordinates::SCREEN, [7, 9, 0, 0, 0, 0], false, 0)]);
        assert_eq!(dimmed.quads[0][0].rgba, 0x4033_6699);

        let quarter = DrawShape { arc_sweep: 90.0, ..inked(shape_kind::CIRCLE, coordinates::SCREEN, [900, 700, 0, 0, 100, 0], true, 0) };
        let pie = drawn(vec![quarter]);
        assert!(!pie.quads.is_empty());
        for quad in pie.quads.iter().map(window) {
            assert!(quad.iter().all(|point| point.0 >= CENTER.0 - 0.01 && point.1 <= CENTER.1 + 0.01), "{quad:?}");
            assert!(at_center(quad[0]) && quad[1..].iter().all(|&point| on_ellipse(point, (100.5, 100.5))));
        }
    }

    fn looking(width: usize, height: usize, pixels: Vec<u8>, look: Look) -> Arc<Image> {
        Arc::new(Image { width, height, bytes: Arc::new(pixels), offset: 0, look })
    }

    #[test]
    fn the_atlas_puts_nearest_images_on_pages_of_their_own_and_premultiplied_ones_straight() {
        let nearest = Look { premultiplied: false, nearest: true };
        let premultiplied = Look { premultiplied: true, nearest: false };
        let atlas = atlas_of(vec![
            ((1, ImageKey::Set(1)), looking(1, 1, vec![64, 32, 0, 128], premultiplied)),
            ((2, ImageKey::Set(1)), looking(2, 1, vec![9; 8], nearest)),
            ((3, ImageKey::Set(1)), image_of(3, 1, 0)),
        ]);
        let place = |owner| atlas.place(owner, ImageKey::Set(1)).unwrap();
        assert_eq!((place(1).page, place(3).page), (0, 0));
        assert_ne!(place(2).page, 0);
        assert!(atlas.pages[place(2).page].nearest && !atlas.pages[0].nearest);
        assert_eq!(atlas.pages[0].canvas.get(place(1).left, place(1).top), Some(u32::from_le_bytes([128, 64, 0, 128])));

        let mut changed = atlas;
        changed.follow(&Images {
            version: 2,
            entries: vec![((2, ImageKey::Set(1)), looking(2, 1, vec![9; 8], Look::default()))],
            ..Images::default()
        });
        assert_eq!(changed.place(2, ImageKey::Set(1)).map(|place| place.page), Some(0), "a changed look packs anew");
    }

    #[test]
    fn an_image_keeps_the_look_its_flags_give() {
        let owner = 44;
        set_image(owner, 7, 1, 1, Some(&[1, 2, 3, 4]), image_flag::PREMULTIPLIED | image_flag::NEAREST).unwrap();
        set_image(owner, 8, 1, 1, Some(&[1, 2, 3, 4]), 0).unwrap();
        let looks: Vec<_> = images_of(owner).into_iter().map(|(key, image)| (key, image.look)).collect();
        assert_eq!(looks, [(ImageKey::Set(7), Look { premultiplied: true, nearest: true }), (ImageKey::Set(8), Look::default())]);
        remove_images(owner);
    }

    #[test]
    fn evenly_spread_dashes_fit_a_closed_path_and_end_an_open_one_on_a_dash() {
        let closed = even(6.0, 10.0, 292.0, true);
        assert!(close(closed.period * 29.0, 292.0) && close(closed.on, 6.0 * 292.0 / 290.0));
        let open = even(5.0, 10.0, 100.0, false);
        assert!(close(open.period * 11.0 - (open.period - open.on), 100.0));
        assert_eq!(even(5.0, 10.0, 3.0, false).on, 3.0, "a path shorter than a dash is one dash");
        assert_eq!(even(0.0, 10.0, 100.0, true), Dash::default());
        assert!(close(box_outline([0.0, 0.0, 100.0, 50.0], 10.0, 2.0), 4.0 * 40.0 + 4.0 * 15.0 + std::f32::consts::TAU * 9.0));
        assert!(close(ellipse_outline([0.0, 0.0, 64.0, 64.0], 4.0, [0.0; 2]), std::f32::consts::TAU * 30.0));
        assert!(close(ellipse_outline([0.0, 0.0, 64.0, 64.0], 4.0, [1.0, std::f32::consts::PI]), std::f32::consts::PI * 30.0));
    }

    fn in_a_font(font: u32, x: i32, y: i32, text: &str) -> DrawShape {
        DrawShape { font, color: INK, ..text_shape(coordinates::SCREEN, x, y, text, 0) }
    }

    fn set_font(font: u32) -> Arc<FontSpec> {
        font::set(1, font, Some("Segoe UI"), 20.0, 400, false).expect("an installed family");
        font::spec(1, font).unwrap()
    }

    #[test]
    fn text_in_a_font_is_a_prim_in_its_lists_order_in_either_resolution() {
        let spec = set_font(7);
        let text = "Hi";
        let box_at = |x| inked(shape_kind::BOX, coordinates::SCREEN, [x, 0, x + 4, 4, 0, 0], true, 0);
        let half = state(shape_kind::OPACITY, [0; 4], 0x8000_0000);
        let shapes =
            vec![box_at(0), half, DrawShape { rotation: 90.0, outline: 2, outline_color: 0xff00_00ff, ..in_a_font(7, 30, 40, text) }, box_at(10)];
        let render = DrawList { text: text.as_bytes().to_vec().into(), ..sharp(shapes) };
        let picture = layered(vec![render], &VIEW);
        assert!(matches!(picture.prims[..], [Prim::RoundRect { .. }, Prim::Text(_), Prim::RoundRect { .. }]), "{:?}", picture.prims);
        let Prim::Text(ref prim) = picture.prims[1] else { unreachable!() };
        assert_eq!((prim.origin, prim.scale, prim.outline), ([30.0, 40.0], [1.0, 1.0], 2.0));
        assert_eq!(prim.turn, 90f32.to_radians());
        let ink = unit_color(INK);
        assert_eq!(prim.inks[..], [[ink[0], ink[1], ink[2], ink[3] * (128.0 / 255.0)]], "the opacity before it fades it");
        assert_eq!(prim.outline_color[..3], [1.0, 0.0, 0.0]);
        assert_eq!(*prim.layout, font::layout(&spec, text.as_bytes(), Pen::Own(INK), Flow::of(&in_a_font(7, 0, 0, text))));
        assert!(picture.mesh.runs.iter().all(|run| run.ink != (Ink::Glyphs { font: 0, page: 0 })), "the game's font draws none of it");

        let shapes = vec![DrawShape { outline: 1, ..in_a_font(7, 10, 20, text) }, in_a_font(99, 0, 0, text)];
        let game = layered(vec![DrawList { text: text.as_bytes().to_vec().into(), ..list(shapes, text, false) }], &VIEW);
        let [Prim::Text(ref prim)] = game.prims[..] else { panic!("{:?}", game.prims) };
        assert_eq!((prim.origin, prim.scale, prim.outline), ([30.0, 60.0], [3.0, 3.0], 3.0), "a game list's lengths grow to the window's");
        assert_eq!(game.canvas.as_ref().unwrap().dirty(), None, "the canvas draws no text in a font");
    }

    #[test]
    fn a_layout_is_made_once_while_its_text_is_drawn() {
        let spec = set_font(8);
        let mut texts = Texts::default();
        let flow = Flow::of(&in_a_font(8, 0, 0, ""));
        let first = texts.get(&spec, b"same", Pen::Code(2), flow);
        texts.turn();
        assert!(Arc::ptr_eq(&first, &texts.get(&spec, b"same", Pen::Code(2), flow)));
        assert!(!Arc::ptr_eq(&first, &texts.get(&spec, b"same", Pen::Code(3), flow)));
        texts.turn();
        texts.turn();
        assert!(!Arc::ptr_eq(&first, &texts.get(&spec, b"same", Pen::Code(2), flow)), "a text not drawn for a screen update is dropped");
    }

    #[test]
    fn without_a_device_text_in_a_font_is_quads_of_the_glyph_pages_in_order() {
        set_font(9);
        let text = "Hi";
        let shapes = vec![
            inked(shape_kind::BOX, coordinates::SCREEN, [0, 0, 4, 4, 0, 0], true, 0),
            DrawShape { shadow_color: 0xff00_0000, shadow_x: 2, shadow_y: 2, ..in_a_font(9, 100, 50, text) },
        ];
        let list = DrawList { text: text.as_bytes().to_vec().into(), ..sharp(shapes) };
        let start = std::time::Instant::now();
        let mesh = loop {
            let mesh = quads_of(&list, &VIEW, &atlas_of(vec![]));
            if mesh.runs.len() > 1 {
                break mesh;
            }
            assert_eq!(mesh.runs.len(), 1, "a text whose glyphs are not ready is not drawn in part");
            assert!(start.elapsed() < std::time::Duration::from_secs(20), "timed out");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let runs: Vec<_> = mesh.runs.iter().map(|run| (run.ink, run.quads)).collect();
        assert_eq!(runs, [(Ink::Atlas { page: 0 }, 1), (Ink::Letters { page: 0 }, 4)], "a shadow and a glyph for each character");
        let [shadow, glyph] = [&mesh.quads[1], &mesh.quads[3]].map(|quad| bounds(quad));
        assert!(glyph.0 >= 100.0 && glyph.0 < 104.0 && glyph.1 >= 50.0, "{glyph:?}");
        assert_eq!((shadow.0, shadow.1), (glyph.0 + 2.0, glyph.1 + 2.0), "the shadow lies 2 pixels right and down");
        assert!(mesh.quads[3].iter().all(|vertex| vertex.rgba == INK) && mesh.quads[1].iter().all(|vertex| vertex.rgba == 0xff00_0000));
    }

    #[test]
    fn text_in_a_font_measures_on_any_thread_as_it_lays_out() {
        let spec = set_font(10);
        let shape = DrawShape { wrap_width: 30, ..in_a_font(10, 0, 0, "") };
        let layout = font::layout(&spec, b"Hello world", Pen::Code(0), Flow::of(&shape));
        let size = std::thread::spawn(move || text_size(1, &shape, b"Hello world", true)).join().unwrap();
        assert_eq!(size, Ok((layout.width.ceil() as i32, layout.height.ceil() as i32)));
        assert_eq!(text_size(1, &DrawShape { font: 11, ..shape }, b"x", false), Err(DrawError::NoFont));
    }

    #[test]
    fn full_glyph_pages_are_emptied_once_a_screen_update_which_is_drawn_again() {
        let raster = font::raster(10.0, None);
        let big = GlyphBitmap { left: 0, top: 0, width: 1000, height: 1000, pixels: vec![255; 2_000_000] };
        let key = |glyph| GlyphKey { face: 0, em: 640, glyph, sub: 0, spread: 0 };
        let mut pages = LetterPages::default();
        pages.turn();
        for glyph in 0..4 {
            assert_eq!(pages.place(key(glyph), &raster, &big).map(|place| place.page), Some(usize::from(glyph)));
        }
        assert!(!pages.again);
        assert_eq!(pages.place(key(4), &raster, &big).map(|place| (place.page, place.left, place.top)), Some((0, 0, 0)));
        assert!(pages.again, "what was drawn from the emptied pages is drawn again");
        for glyph in 5..8 {
            assert!(pages.place(key(glyph), &raster, &big).is_some());
        }
        assert_eq!(pages.place(key(8), &raster, &big), None, "emptied once a screen update");
        pages.turn();
        assert!(pages.place(key(8), &raster, &big).is_some());
    }

    #[test]
    fn a_font_set_again_shows_in_the_text_already_drawn() {
        set_font(12);
        let text = "Wide words";
        let list = Arc::new(DrawList { text: text.as_bytes().to_vec().into(), ..sharp(vec![in_a_font(12, 0, 0, text)]) });
        let (palette, colors) = game_colors();
        let game = GameColors { palette: &palette, font: &colors };
        let mut picture = Picture { layered: true, ..Picture::default() };
        picture.draw(scene(1), &VIEW, game, None, &[Arc::clone(&list)], &mut Fixed);
        let width = |picture: &Picture| match &picture.prims[..] {
            [Prim::Text(prim)] => prim.layout.width,
            prims => panic!("{prims:?}"),
        };
        let before = width(&picture);
        font::set(1, 12, Some("Consolas"), 40.0, 400, false).expect("an installed family");
        picture.compose(&VIEW, game, &mut Fixed);
        assert!(width(&picture) > before * 1.5, "{before} {}", width(&picture));
    }

    #[test]
    fn memory_that_cannot_be_had_is_an_error_not_an_abort() {
        assert_eq!(buffer(usize::MAX / 2), Err(DrawError::OutOfMemory));
        let mut canvas = Canvas::new(4, 4);
        assert!(!canvas.try_resize(usize::MAX / 8, 1));
        assert_eq!((canvas.width(), canvas.height(), canvas.pixels().len()), (0, 0, 0));
        assert!(canvas.try_resize(3, 2));
        assert_eq!(canvas.pixels().len(), 6);
    }

    fn on_unit(shape: DrawShape, unit: u64, at: [f32; 2], span: [f32; 2]) -> DrawShape {
        DrawShape { target: target::UNIT, target_id: unit, target_x: at[0], target_y: at[1], span_x: span[0], span_y: span[1], ..shape }
    }

    fn with_unit() -> View {
        let unit = anchor::Unit { id: 7, collision: [300.0, 600.0, 420.0, 660.0], picture: None, orders: Some((4, 6)) };
        let frame = anchor::Frame { size: [1920.0, 1440.0], game: [640.0, 480.0], units: vec![unit], ..anchor::Frame::default() };
        View { targets: Some(Arc::new(frame)), ..VIEW }
    }

    #[test]
    fn a_shape_on_a_unit_starts_at_its_point_reaches_by_its_span_and_one_on_an_unseen_unit_draws_nothing() {
        let bar = on_unit(inked(shape_kind::BOX, 0, [0, 2, 0, 6, 0, 0], true, 0), 7, [0.0, 1.0], [1.0, 0.0]);
        let ring = on_unit(inked(shape_kind::CIRCLE, 0, [0, 0, 0, 0, 2, 0], false, 1), 7, [0.5, 0.5], [0.5, 0.5]);
        let lost = on_unit(inked(shape_kind::BOX, 0, [0, 0, 5, 5, 0, 0], true, 0), 8, [0.0, 0.0], [0.0, 0.0]);
        let render = absolute(&layered(vec![sharp(vec![bar, ring, lost])], &with_unit()));
        assert_eq!(render.len(), 2, "{render:?}");
        assert!(matches!(render[0], Prim::RoundRect { rect: [300.0, 662.0, 420.0, 666.0], .. }), "{:?}", render[0]);
        let Prim::Ellipse { rect, .. } = render[1] else { panic!("{:?}", render[1]) };
        assert_eq!(rect, [298.0, 568.0, 423.0, 693.0], "radius 2 plus half the unit, around its middle");
        let game = absolute(&layered(vec![list(vec![bar], "", false)], &with_unit()));
        assert!(matches!(game[..], [Prim::RoundRect { rect: [300.0, 666.0, 420.0, 678.0], .. }]), "game pixels from the point: {game:?}");
        assert!(layered(vec![sharp(vec![bar])], &VIEW).prims.is_empty(), "no target known yet");
    }

    #[test]
    fn a_placed_shape_of_a_game_list_leaves_the_canvas_to_the_renderer() {
        let dot = shape(shape_kind::DOT, coordinates::SCREEN, [3, 3, 0, 0, 0, 0], false);
        let placed =
            DrawShape { layer: bwrapi_protocol::draw::layer::WORLD, ..inked(shape_kind::BOX, coordinates::SCREEN, [10, 10, 20, 20, 0, 0], true, 0) };
        let game = list(vec![dot, placed], "", false);
        assert!(!game.quad(&dot) && game.quad(&placed));
        let picture = layered(vec![game], &VIEW);
        assert!(matches!(picture.prims[..], [Prim::RoundRect { rect: [30.0, 30.0, 60.0, 60.0], .. }]), "{:?}", picture.prims);
        assert_eq!(picture.items.iter().map(|item| item.place).collect::<Vec<_>>(), [Some(Depth::Layer(bwrapi_protocol::draw::layer::WORLD))]);
    }

    #[test]
    fn the_renderers_quads_go_where_their_shapes_layer_puts_them() {
        let over =
            DrawShape { layer: bwrapi_protocol::draw::layer::CURSOR, ..inked(shape_kind::BOX, coordinates::SCREEN, [0, 0, 4, 4, 0, 0], true, 0) };
        let under = DrawShape { layer: bwrapi_protocol::draw::layer::UNDER_UNIT, ..on_unit(over, 7, [0.0, 0.0], [1.0, 1.0]) };
        let plain = inked(shape_kind::BOX, coordinates::SCREEN, [0, 0, 4, 4, 0, 0], true, 0);
        let mesh = quads_of(&sharp(vec![plain, over, under, plain]), &with_unit(), &atlas_of(vec![]));
        let places: Vec<_> = mesh.runs.iter().map(|run| (run.place, run.quads)).collect();
        assert_eq!(places, [(Depth::Console, 1), (Depth::Layer(bwrapi_protocol::draw::layer::CURSOR), 1), (Depth::Under(7), 1), (Depth::Console, 1)]);
    }

    #[test]
    fn a_kept_shape_of_a_unit_off_the_screen_lies_on_its_edge_turned_toward_it() {
        let unit = anchor::Unit { id: 7, collision: [-900.0, 600.0, -860.0, 640.0], picture: None, orders: None };
        let frame = anchor::Frame { size: [1920.0, 1440.0], game: [640.0, 480.0], units: vec![unit], ..anchor::Frame::default() };
        let view = View { targets: Some(Arc::new(frame)), ..VIEW };
        let arrow = DrawShape {
            target_edge: bwrapi_protocol::draw::target_edge::KEEP | bwrapi_protocol::draw::target_edge::TURN,
            ..on_unit(inked(shape_kind::BOX, 0, [-40, -6, 0, 6, 0, 0], true, 0), 7, [0.5, 0.5], [0.0, 0.0])
        };
        let gone = DrawShape { target_edge: 0, ..arrow };
        let prims = absolute(&layered(vec![sharp(vec![arrow, gone])], &view));
        let [Prim::RoundRect { rect, turn, .. }] = prims[..] else { panic!("{prims:?}") };
        assert_eq!(rect, [0.0, 614.0, 40.0, 626.0], "moved inward onto the screen");
        assert!((f64::from(turn) - std::f64::consts::PI).abs() < 1e-6, "pointing left: {turn}");
    }

    #[test]
    fn only_the_moving_shape_is_composed_again_and_nothing_once_it_rests() {
        let (palette, font) = game_colors();
        let game = GameColors { palette: &palette, font: &font };
        let still = inked(shape_kind::BOX, coordinates::SCREEN, [10, 10, 50, 50, 0, 0], true, 0);
        let moving = |x: i32| DrawShape {
            key: 1,
            duration: 1000,
            enter_alpha: 255,
            ..inked(shape_kind::BOX, coordinates::MOUSE, [x, 0, x + 20, 20, 0, 0], true, 0)
        };
        let mut motion = Motion::default();
        let mut picture = Picture { layered: true, ..Picture::default() };
        let mut frame = |picture: &mut Picture, now: f64, list: &Arc<DrawList>| {
            let lists = motion.frame(now, std::slice::from_ref(list));
            match picture.layers.is_empty() {
                true => picture.draw(scene(1), &VIEW, game, None, &lists, &mut Fixed),
                false => {
                    picture.layers[0].0 = Arc::clone(&lists[0]);
                    picture.compose(&VIEW, game, &mut Fixed);
                }
            }
            picture.known = vec![true; picture.sheets.count()];
            picture.work.iter().map(|work| work.regions.len()).sum::<usize>()
        };
        let first = Arc::new(sharp(vec![still, moving(0)]));
        assert_eq!(frame(&mut picture, 0.0, &first), 2);
        assert_eq!(frame(&mut picture, 2.0, &first), 0, "at rest");
        let second = Arc::new(sharp(vec![still, moving(100)]));
        assert_eq!(frame(&mut picture, 2.0, &second), 0, "moving from where it was");
        assert_eq!(frame(&mut picture, 2.5, &second), 1, "the moving shape alone, in a group of its own");
        let at = picture.mesh.quads.last().map(|quad| corners(quad)[0]).unwrap();
        assert!((at.0 - 79.0 / 3.0).abs() < 0.01 && (at.1 - 59.0 / 3.0).abs() < 0.01, "halfway, by the cursor: {at:?}");
        assert_eq!(frame(&mut picture, 3.0, &second), 1, "once more where it rests");
        assert_eq!(frame(&mut picture, 3.1, &second), 0);
        let slide = DrawShape { kind: shape_kind::OPACITY, color: 0xff00_0000, key: 2, duration: 1000, enter_y: 300, ..DrawShape::default() };
        let panel = Arc::new(sharp(vec![slide, still, moving(100)]));
        frame(&mut picture, 4.0, &panel);
        assert_eq!(frame(&mut picture, 4.5, &panel), 0, "a panel sliding in moves its quads");
    }

    #[test]
    fn an_opacitys_motion_fades_and_moves_the_shapes_after_it_on_either_path() {
        let opacity = DrawShape { kind: shape_kind::OPACITY, color: 0xff00_0000, ..DrawShape::default() };
        let square = inked(shape_kind::BOX, coordinates::SCREEN, [10, 10, 20, 20, 0, 0], true, 0);
        let pose = Pose { offset: [5.0, -2.0], alpha: 0.5, ..Pose::REST };
        let list =
            DrawList { live: vec![Live { look: pose, moving: true, ..Live::of(&opacity) }, Live::of(&square)], ..sharp(vec![opacity, square]) };
        let picture = layered(vec![list], &VIEW);
        assert_eq!(absolute(&picture), [Prim::round_rect([15.0, 8.0, 25.0, 18.0], 0.0, 0.0, 0.0, unit_color(INK))]);
        assert_eq!(picture.items[0].alpha, 0.5, "the group's quad fades, not what it composes");
        assert_eq!(picture.mesh.quads[0][0].rgba, 0x80ff_ffff);
        let list =
            DrawList { live: vec![Live { look: pose, moving: true, ..Live::of(&opacity) }, Live::of(&square)], ..sharp(vec![opacity, square]) };
        let mesh = quads_of(&list, &VIEW, &atlas_of(vec![]));
        assert_eq!(bounds(&mesh.quads[0]), (15.0, 8.0, 25.0, 18.0));
        assert_eq!(mesh.quads[0][0].rgba >> 24, 0x40);
    }

    #[test]
    fn the_queue_path_puts_the_text_after_a_placed_shape_back_on_the_console() {
        let under = DrawShape {
            layer: bwrapi_protocol::draw::layer::UNDER_UNIT,
            ..on_unit(inked(shape_kind::BOX, 0, [0, 0, 4, 4, 0, 0], true, 0), 7, [0.0; 2], [1.0; 2])
        };
        let label = DrawShape { color: INK, ..text_shape(coordinates::SCREEN, 5, 4, "ab", 0) };
        let list = DrawList { text: b"ab".to_vec().into(), ..sharp(vec![under, label]) };
        let (palette, font) = game_colors();
        let mut picture = Picture { atlas: atlas_of(vec![]), ..Picture::default() };
        let view = with_unit();
        picture.draw(scene(1), &view, GameColors { palette: &palette, font: &font }, None, &[Arc::new(list)], &mut Fixed);
        let places: Vec<_> = picture.mesh.runs.iter().map(|run| (run.ink, run.place)).collect();
        assert_eq!(places, [(Ink::Atlas { page: 0 }, Depth::Under(7)), (Ink::Glyphs { font: 0, page: 0 }, Depth::Console)]);
    }

    #[test]
    fn groups_the_sheets_cannot_hold_are_drawn_from_the_atlas() {
        let whole = |unit: u64| {
            let shape =
                DrawShape { layer: bwrapi_protocol::draw::layer::UNDER_UNIT, ..inked(shape_kind::BOX, 0, [-2000, -2000, 2000, 2000, 0, 0], true, 0) };
            on_unit(shape, unit, [0.0; 2], [0.0; 2])
        };
        let units = (0..10).map(|id| anchor::Unit { id, collision: [100.0, 100.0, 140.0, 140.0], picture: None, orders: Some((1, 2)) }).collect();
        let frame = anchor::Frame { size: [1920.0, 1440.0], game: [640.0, 480.0], units, ..anchor::Frame::default() };
        let view = View { targets: Some(Arc::new(frame)), ..VIEW };
        let (palette, font) = game_colors();
        let mut picture = Picture { layered: true, atlas: atlas_of(vec![]), ..Picture::default() };
        let lists = [Arc::new(sharp((0..10).map(whole).collect()))];
        picture.draw(scene(1), &view, GameColors { palette: &palette, font: &font }, None, &lists, &mut Fixed);
        assert!(picture.overflowed && !picture.layered && picture.prims.is_empty());
        assert_eq!(picture.mesh.runs.len(), 10);
        assert!(picture.mesh.runs.iter().all(|run| run.ink == Ink::Atlas { page: 0 }));
    }

    #[test]
    fn a_glass_shape_lays_its_backdrop_under_its_color_on_a_sheet_of_its_own_composed_at_every_update() {
        let panel = DrawShape {
            radius: 6,
            backdrop_blur: 12,
            backdrop_darken: 51,
            backdrop_desaturate: 255,
            ..inked(shape_kind::BOX, coordinates::SCREEN, [10, 20, 50, 40, 0, 0], true, 0)
        };
        let plain = inked(shape_kind::BOX, coordinates::SCREEN, [100, 20, 140, 40, 0, 0], true, 0);
        let mut picture = layered(vec![sharp(vec![panel, plain])], &VIEW);
        let backdrop = Prim::Backdrop {
            rect: [10.0, 20.0, 50.0, 40.0],
            radius: 6.0,
            feather: 0.0,
            turn: 0.0,
            round: false,
            blur: 12.0,
            darken: 0.2,
            desaturate: 1.0,
            at: [0.0; 2],
        };
        assert_eq!(absolute(&picture)[..2], [backdrop, Prim::round_rect([10.0, 20.0, 50.0, 40.0], 6.0, 0.0, 0.0, unit_color(INK))]);
        assert_eq!(picture.sheets.count(), 2);
        let glassy: Vec<bool> = (0..2).map(|sheet| picture.sheets.glassy(sheet)).collect();
        assert_eq!(glassy, [true, false], "the glass first, as its list draws it first");
        let Some(Prim::Backdrop { at, .. }) = picture.work[0].prims.iter().find(|prim| matches!(prim, Prim::Backdrop { .. })) else { panic!() };
        assert_eq!(*at, [9.0, 19.0], "its sheet pixel lies where the screen's is");
        let (palette, font) = game_colors();
        picture.known = vec![true; 2];
        picture.everything = false;
        picture.compose(&VIEW, GameColors { palette: &palette, font: &font }, &mut Fixed);
        assert_eq!((picture.work[0].regions.len(), picture.work[1].regions.len()), (1, 0));
        picture.compose(&VIEW, GameColors { palette: &palette, font: &font }, &mut Fixed);
        assert_eq!((picture.work[0].regions.len(), picture.work[1].regions.len()), (1, 0), "the same lists and screen: the glass again");
        let without = layered(vec![sharp(vec![DrawShape { kind: shape_kind::LINE, ..panel }])], &VIEW);
        assert!(!absolute(&without).iter().any(|prim| matches!(prim, Prim::Backdrop { .. })), "a line has no backdrop");
        let world = layered(vec![sharp(vec![DrawShape { layer: bwrapi_protocol::draw::layer::TERRAIN, ..panel }])], &VIEW);
        assert!(!absolute(&world).iter().any(|prim| matches!(prim, Prim::Backdrop { .. })), "glass on the world draws its color alone");
    }
}
