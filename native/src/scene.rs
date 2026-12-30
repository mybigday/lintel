//! The scene tree on the render thread: nodes, props, and the transaction decoder (§3.2).

use std::collections::{HashMap, HashSet};

use skia_safe::{Color, Matrix};

use crate::schema::*;
use crate::text::TextCtx;
use crate::yoga::{self, edge, Dim, NodeRef};

pub type Tag = u32;

/// The root container (ROOT_TAG in the JS renderer): a View sized to the window. React may put
/// any number of children in it, as in RN.
pub const ROOT: Tag = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    View,
    Text,
    RawText,
    Image,
    Video,
    Lottie,
    Svg,
    Rive,
    WebView,
    /// expo-gl GLView: the frames of a WebGL context (native/src/webgl.rs).
    GlView,
    ScrollView,
    TextInput,
}

impl Kind {
    fn from_u32(v: u32) -> Kind {
        match v {
            NODE_TEXT => Kind::Text,
            NODE_RAW_TEXT => Kind::RawText,
            NODE_IMAGE => Kind::Image,
            NODE_VIDEO => Kind::Video,
            NODE_LOTTIE => Kind::Lottie,
            NODE_SVG => Kind::Svg,
            NODE_SCROLL_VIEW => Kind::ScrollView,
            NODE_TEXT_INPUT => Kind::TextInput,
            NODE_RIVE => Kind::Rive,
            NODE_WEB_VIEW => Kind::WebView,
            NODE_GL_VIEW => Kind::GlView,
            _ => Kind::View,
        }
    }
}

/// One transform function. Angles are in degrees.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TOp {
    pub kind: u32,
    pub value: f32,
}

/// A decoded prop value (§3.2 valueRef).
pub enum Value<'a> {
    Null,
    Num(f64),
    Str(&'a str),
    Color(u32),
    Percent(f64),
    Transform(Vec<TOp>),
    Bool(bool),
    Auto,
}

const TAG_SHIFT: u32 = 28;
const PAYLOAD: u32 = (1 << TAG_SHIFT) - 1;

pub fn decode<'a>(v: u32, nums: &[f64], strings: &'a [String]) -> Value<'a> {
    let i = (v & PAYLOAD) as usize;
    match v >> TAG_SHIFT {
        1 => Value::Num(nums[i]),
        2 => Value::Str(&strings[i]),
        3 => Value::Color(nums[i] as u32),
        4 => Value::Percent(nums[i]),
        5 => Value::Transform(decode_transform(nums, i)),
        6 => Value::Bool(i != 0),
        7 => Value::Auto,
        _ => Value::Null,
    }
}

/// nums[i] = count, then (kind, value) pairs.
pub fn decode_transform(nums: &[f64], i: usize) -> Vec<TOp> {
    let count = nums[i] as usize;
    (0..count)
        .map(|k| TOp {
            kind: nums[i + 1 + 2 * k] as u32,
            value: nums[i + 2 + 2 * k] as f32,
        })
        .collect()
}

impl Value<'_> {
    fn dim(&self) -> Dim {
        match self {
            Value::Num(n) => Dim::Point(*n as f32),
            Value::Percent(p) => Dim::Percent(*p as f32),
            Value::Auto => Dim::Auto,
            _ => Dim::Undefined,
        }
    }
    fn num(&self) -> Option<f32> {
        match self {
            Value::Num(n) => Some(*n as f32),
            _ => None,
        }
    }
    fn str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    fn color(&self) -> Option<Color> {
        match self {
            // JS packs colors as 0xRRGGBBAA.
            Value::Color(c) => Some(Color::from_argb(
                (c & 0xff) as u8,
                (c >> 24) as u8,
                (c >> 16) as u8,
                (c >> 8) as u8,
            )),
            _ => None,
        }
    }
    fn bool(&self) -> bool {
        matches!(self, Value::Bool(true))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PointerEvents {
    #[default]
    Auto,
    None,
    BoxNone,
    BoxOnly,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ResizeMode {
    #[default]
    Cover,
    Contain,
    Stretch,
    Center,
    Repeat,
}

/// Text props. `None` means "inherit from the parent span".
#[derive(Clone, Default, Debug)]
pub struct TextStyle {
    pub color: Option<Color>,
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    pub font_weight: Option<i32>,
    pub italic: Option<bool>,
    pub line_height: Option<f32>,
    pub letter_spacing: Option<f32>,
    pub text_align: Option<String>,
    pub decoration: Option<String>,
    pub number_of_lines: Option<usize>,
    pub ellipsize: Option<String>,
}

/// Filters on an Image's picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageFilterSpec {
    /// RN `blurRadius` (px).
    pub blur_radius: f32,
    /// A 4x5 colour matrix, row-major, offsets in 0..1 (as Skia and SVG feColorMatrix).
    pub matrix: Option<[f32; 20]>,
    /// Gaussian blur sigma (react-native-skia `Blur`).
    pub blur: f32,
    /// How the blur reads past the picture's edge.
    pub blur_tile: Option<skia_safe::TileMode>,
}

impl ImageFilterSpec {
    /// From `{ colorMatrix?: [20 numbers], blur?: n, blurMode?: "clamp" | "repeat" | "mirror" |
    /// "decal" }`; None clears it (blurRadius stays).
    fn set_json(&mut self, json: Option<&str>) {
        let v: Option<serde_json::Value> = json.and_then(|j| serde_json::from_str(j).ok());
        let v = v.as_ref();
        self.matrix = v
            .and_then(|v| v.get("colorMatrix")?.as_array())
            .map(|m| {
                m.iter()
                    .filter_map(|x| x.as_f64())
                    .map(|x| x as f32)
                    .collect::<Vec<_>>()
            })
            .and_then(|m| <[f32; 20]>::try_from(m).ok());
        self.blur = v
            .and_then(|v| v.get("blur")?.as_f64())
            .map_or(0.0, |b| (b as f32).max(0.0));
        self.blur_tile = match v.and_then(|v| v.get("blurMode")?.as_str()) {
            Some("repeat") => Some(skia_safe::TileMode::Repeat),
            Some("mirror") => Some(skia_safe::TileMode::Mirror),
            Some("decal") => Some(skia_safe::TileMode::Decal),
            _ => Some(skia_safe::TileMode::Clamp),
        };
    }

    /// The blur sigma: the image filter's, else RN's radius as Skia converts a radius.
    pub fn sigma(&self) -> f32 {
        if self.blur > 0.0 {
            self.blur
        } else if self.blur_radius > 0.0 {
            self.blur_radius * 0.57735 + 0.5
        } else {
            0.0
        }
    }
}

/// A linear gradient in the node's box: points in fractions of its size (0..1).
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub colors: Vec<Color>,
    pub start: (f32, f32),
    pub end: (f32, f32),
    /// Where each colour sits (0..1); None spreads them evenly.
    pub locations: Option<Vec<f32>>,
}

/// A blur of what is painted behind the node, in its rounded box (`compat/blur.js`).
#[derive(Clone, Debug, PartialEq)]
pub struct Backdrop {
    /// Gaussian sigma.
    pub sigma: f32,
    /// Painted over the blur.
    pub tint: Option<Color>,
    /// Where the blur shows (its alpha), for a progressive blur; None: everywhere.
    pub mask: Option<Gradient>,
}

impl Backdrop {
    /// `{ blur: sigma, tint?: 0xRRGGBBAA, mask?: <a gradient, as linearGradient> }`.
    fn parse(json: &str) -> Option<Backdrop> {
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        Some(Backdrop {
            sigma: v.get("blur")?.as_f64()?.max(0.0) as f32,
            tint: v
                .get("tint")
                .and_then(|c| c.as_u64())
                .map(|c| packed_color(c as u32)),
            mask: v.get("mask").and_then(Gradient::from_value),
        })
    }
}

/// A colour as JS packs it (0xRRGGBBAA).
fn packed_color(c: u32) -> Color {
    Color::from_argb(c as u8, (c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8)
}

impl Gradient {
    /// From the JSON of `compat/stubs/linear-gradient.js`: `{ colors: [0xRRGGBBAA, ...],
    /// start: [x, y], end: [x, y], locations?: [..] }`.
    fn parse(json: &str) -> Option<Gradient> {
        Gradient::from_value(&serde_json::from_str(json).ok()?)
    }

    fn from_value(v: &serde_json::Value) -> Option<Gradient> {
        let point = |key: &str, default: (f32, f32)| {
            v.get(key)
                .and_then(|p| Some((p.get(0)?.as_f64()? as f32, p.get(1)?.as_f64()? as f32)))
                .unwrap_or(default)
        };
        let colors: Vec<Color> = v
            .get("colors")?
            .as_array()?
            .iter()
            .filter_map(|c| c.as_u64())
            .map(|c| packed_color(c as u32))
            .collect();
        if colors.is_empty() {
            return None;
        }
        let locations = v
            .get("locations")
            .and_then(|l| l.as_array())
            .map(|l| {
                l.iter()
                    .filter_map(|x| x.as_f64())
                    .map(|x| x as f32)
                    .collect::<Vec<_>>()
            })
            .filter(|l| l.len() == colors.len());
        Some(Gradient {
            colors,
            start: point("start", (0.5, 0.0)),
            end: point("end", (0.5, 1.0)),
            locations,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Style {
    pub background: Option<Color>,
    pub border_color: Color,
    /// Per-side colours (top, right, bottom, left); None uses `border_color`.
    pub side_colors: [Option<Color>; 4],
    pub shadow: Shadow,
    pub radius: f32,
    pub corner_radius: [Option<f32>; 4], // tl, tr, br, bl
    pub opacity: f32,
    pub transform: Vec<TOp>,
    pub z_index: i32,
    pub pointer_events: PointerEvents,
    pub overflow_hidden: bool,
    pub display_none: bool,
    pub text: TextStyle,
    pub source: Option<String>,
    pub resize_mode: ResizeMode,
    pub tint: Option<Color>,
    /// Painted over the background (react-native-linear-gradient).
    pub gradient: Option<Gradient>,
    /// A blur of what is behind the node (BlurView).
    pub backdrop: Option<Backdrop>,
    /// Image: RN's `blurRadius`, and Lintel's `imageFilter` prop (color matrix, blur).
    pub image_filter: ImageFilterSpec,
    pub paused: bool,
    pub muted: bool,
    pub volume: f32,
    pub looping: bool,
    /// Lottie playback rate (negative plays backwards).
    pub speed: f64,
    /// GLView: the WebGL context whose frames it shows (0: none).
    pub gl_context: u32,
    pub auto_play: bool,
    /// onProgress period (ms), RN `progressUpdateInterval`.
    pub progress_interval_ms: f32,
    /// Video: how long a network source buffers (ms; VLC's `:network-caching`). Read when the
    /// player is built.
    pub network_caching_ms: Option<f32>,
    /// Video: a display aspect ratio (width / height) in place of the video's own (VLC's
    /// `videoAspectRatio`).
    pub video_aspect: Option<f32>,
    pub on_layout: bool,
    /// JS listens to hover moves (onPointerMove/Enter/Leave without a press) or to the wheel.
    pub on_hover: bool,
    pub on_wheel: bool,
    pub on_text_layout: bool,
    /// ScrollView: the scroll axis, and whether a person can scroll it.
    pub horizontal: bool,
    pub scroll_enabled: bool,
    pub input: InputProps,
}

/// TextInput props (§4).
#[derive(Clone, Copy, Debug)]
pub struct InputProps {
    pub editable: bool,
    pub multiline: bool,
    pub selection_color: Option<Color>,
    pub cursor_color: Option<Color>,
    pub placeholder_color: Option<Color>,
    /// UTF-16 units, as React Native counts them.
    pub max_length: Option<usize>,
    pub secure: bool,
    pub blur_on_submit: Option<bool>,
}

impl Default for InputProps {
    fn default() -> Self {
        InputProps {
            editable: true,
            multiline: false,
            selection_color: None,
            cursor_color: None,
            placeholder_color: None,
            max_length: None,
            secure: false,
            blur_on_submit: None,
        }
    }
}

/// The text of a TextInput, owned by the render thread as a native text view owns it in React
/// Native (text_input.rs). Indices are UTF-16 units.
#[derive(Clone, Debug, Default)]
pub struct Edit {
    pub value: String,
    /// Where the selection started and where it moves.
    pub anchor: usize,
    pub focus: usize,
    /// Edits made here (each sends `onChange` with this count).
    pub event_count: u32,
    /// The count JS had seen when it sent its value (`mostRecentEventCount`). JS's value
    /// replaces this one only when it is not older than the last edit.
    pub js_count: u32,
    pub placeholder: String,
}

impl Edit {
    pub fn len(&self) -> usize {
        self.value.encode_utf16().count()
    }
    pub fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }
    /// The selection inside the value.
    pub fn clamp(&mut self) {
        let len = self.len();
        self.anchor = self.anchor.min(len);
        self.focus = self.focus.min(len);
    }
}

impl Default for Style {
    fn default() -> Self {
        Style {
            background: None,
            border_color: Color::BLACK,
            side_colors: [None; 4],
            shadow: Shadow::default(),
            radius: 0.0,
            corner_radius: [None; 4],
            opacity: 1.0,
            transform: Vec::new(),
            z_index: 0,
            pointer_events: PointerEvents::Auto,
            overflow_hidden: false,
            display_none: false,
            text: TextStyle::default(),
            source: None,
            resize_mode: ResizeMode::Cover,
            tint: None,
            gradient: None,
            image_filter: ImageFilterSpec::default(),
            backdrop: None,
            paused: false,
            muted: false,
            volume: 1.0,
            looping: false,
            speed: 1.0,
            gl_context: 0,
            auto_play: false,
            progress_interval_ms: 250.0,
            network_caching_ms: None,
            video_aspect: None,
            on_layout: false,
            on_hover: false,
            on_wheel: false,
            on_text_layout: false,
            horizontal: false,
            scroll_enabled: true,
            input: InputProps::default(),
        }
    }
}

/// RN shadow props, drawn as react-native-web draws them (a CSS box-shadow): outside the
/// border box only, blur radius `radius` (Gaussian sigma radius / 2).
#[derive(Clone, Copy, Debug, Default)]
pub struct Shadow {
    pub color: Option<Color>,
    /// Multiplies the colour's alpha; unset means 1, as in react-native-web.
    pub opacity: Option<f32>,
    pub radius: f32,
    pub offset: [f32; 2],
}

impl Shadow {
    /// The colour to draw, or None when the shadow is invisible.
    pub fn paint_color(&self) -> Option<Color> {
        let c = self.color?;
        let a = (c.a() as f32 * self.opacity.unwrap_or(1.0).clamp(0.0, 1.0)).round() as u8;
        (a > 0).then(|| c.with_a(a))
    }
}

impl Style {
    pub fn radii(&self) -> [f32; 4] {
        self.corner_radius.map(|r| r.unwrap_or(self.radius))
    }

    /// Border colours (top, right, bottom, left).
    pub fn border_colors(&self) -> [Color; 4] {
        self.side_colors.map(|c| c.unwrap_or(self.border_color))
    }
}

/// Values written by a running animation. They replace the static props (WAAPI composite: replace).
#[derive(Clone, Default, Debug)]
pub struct AnimOverride {
    pub transform: Option<Vec<TOp>>,
    pub opacity: Option<f32>,
}

pub struct Node {
    pub tag: Tag,
    pub kind: Kind,
    pub yg: NodeRef,
    pub parent: Option<Tag>,
    pub children: Vec<Tag>,
    pub style: Style,
    pub text: String,
    pub text_ctx: Option<Box<TextCtx>>,
    /// Layout relative to the parent: x, y, width, height.
    pub layout: [f32; 4],
    pub anim: AnimOverride,
    /// Last frame's device-independent world matrix (for hit test and measure).
    pub world: Matrix,
    pub reported_layout: Option<[f32; 4]>,
    /// Set when this subtree has a running animation, so it gets a compositor layer.
    pub layer: bool,
    /// ScrollView: how far the content is scrolled (x, y). Paint moves the children by it.
    pub scroll_offset: [f32; 2],
    /// TextInput: its text and selection.
    pub edit: Option<Box<Edit>>,
}

impl Node {
    pub fn effective_opacity(&self) -> f32 {
        self.anim.opacity.unwrap_or(self.style.opacity)
    }
    pub fn effective_transform(&self) -> &[TOp] {
        self.anim
            .transform
            .as_deref()
            .unwrap_or(&self.style.transform)
    }
}

pub struct Transaction {
    pub seq: u32,
    pub ops: Vec<u32>,
    pub nums: Vec<f64>,
    pub strings: Vec<String>,
}

/// Work the scene asks other parts of the render thread to do after applying a transaction.
#[derive(Default)]
pub struct SideEffects {
    pub image_requests: Vec<(Tag, String)>,
    pub deleted: Vec<Tag>,
    /// Video and Lottie nodes whose player props changed.
    pub media_props: Vec<Tag>,
    /// New Lottie animation JSON (`animationJson`), kept out of `Style`.
    pub lottie_sources: Vec<(Tag, String)>,
    /// New Rive settings (`riveSource` JSON: url, names, fit, alignment, autoplay).
    #[cfg_attr(not(feature = "rive"), allow(dead_code))]
    pub rive_sources: Vec<(Tag, String)>,
    /// New web view settings (`webConfig` JSON: source, user agent, scripts).
    #[cfg_attr(not(feature = "webview"), allow(dead_code))]
    pub web_configs: Vec<(Tag, String)>,
    /// New SVG document text (`svgXml`), kept out of `Style`.
    pub svg_sources: Vec<(Tag, String)>,
}

pub struct Scene {
    pub nodes: HashMap<Tag, Node>,
    /// The Yoga node of `ROOT`, owned by that node.
    pub root_yg: NodeRef,
    pub width: f32,
    pub height: f32,
    pub layout_dirty: bool,
    pub paint_dirty: bool,
    /// Nodes that `apply` changed, for the render thread to drop the cached layers that hold
    /// them; `touched_all` when a change reaches every node (a new root child).
    pub touched: Vec<Tag>,
    pub touched_all: bool,
    pub dirty_text_roots: HashSet<Tag>,
    /// IME composition of the focused TextInput, drawn into its text (text_input.rs).
    pub preedit: Option<Preedit>,
}

/// Text an IME is composing: drawn at `at` (UTF-16) in the paragraph of `root`, underlined.
#[derive(Clone, Debug, PartialEq)]
pub struct Preedit {
    pub root: Tag,
    pub at: usize,
    pub text: String,
    /// Caret inside `text`, in UTF-16 units.
    pub cursor: usize,
}

impl Scene {
    pub fn new(width: f32, height: f32) -> Scene {
        let mut scene = Scene {
            nodes: HashMap::new(),
            root_yg: std::ptr::null_mut(),
            width,
            height,
            layout_dirty: true,
            paint_dirty: true,
            touched: Vec::new(),
            touched_all: false,
            dirty_text_roots: HashSet::new(),
            preedit: None,
        };
        scene.create(ROOT, Kind::View);
        scene.root_yg = scene.nodes[&ROOT].yg;
        unsafe {
            yoga::YGNodeStyleSetWidth(scene.root_yg, width);
            yoga::YGNodeStyleSetHeight(scene.root_yg, height);
        }
        scene
    }

    pub fn resize(&mut self, width: f32, height: f32) {
        self.width = width;
        self.height = height;
        unsafe {
            yoga::YGNodeStyleSetWidth(self.root_yg, width);
            yoga::YGNodeStyleSetHeight(self.root_yg, height);
        }
        self.layout_dirty = true;
        self.paint_dirty = true;
    }

    pub fn apply(&mut self, tx: &Transaction, fx: &mut SideEffects) {
        let ops = &tx.ops;
        let mut i = 0;
        while i < ops.len() {
            match ops[i] {
                OP_CREATE => {
                    self.create(ops[i + 1], Kind::from_u32(ops[i + 2]));
                    i += 3;
                }
                OP_SET_PROPS => {
                    let tag = ops[i + 1];
                    let count = ops[i + 2] as usize;
                    self.touched.push(tag);
                    for k in 0..count {
                        let pid = ops[i + 3 + 2 * k];
                        let vref = ops[i + 4 + 2 * k];
                        self.set_prop(tag, pid, decode(vref, &tx.nums, &tx.strings), fx);
                    }
                    i += 3 + 2 * count;
                }
                OP_SET_TEXT => {
                    let tag = ops[i + 1];
                    let text = tx.strings[ops[i + 2] as usize].clone();
                    self.touched.push(tag);
                    if let Some(node) = self.nodes.get_mut(&tag) {
                        node.text = text;
                    }
                    self.mark_text_dirty(tag);
                    i += 3;
                }
                OP_APPEND_CHILD => {
                    self.touched.push(ops[i + 1]);
                    self.insert(ops[i + 1], ops[i + 2], None);
                    i += 3;
                }
                OP_INSERT_BEFORE => {
                    self.touched.push(ops[i + 1]);
                    self.insert(ops[i + 1], ops[i + 2], Some(ops[i + 3]));
                    i += 4;
                }
                OP_REMOVE_CHILD => {
                    self.touched.push(ops[i + 1]);
                    self.remove(ops[i + 1], ops[i + 2]);
                    i += 3;
                }
                OP_DELETE => {
                    self.delete(ops[i + 1]);
                    fx.deleted.push(ops[i + 1]);
                    i += 2;
                }
                // Replace every child of the root with `child` (0: none).
                OP_SET_ROOT_CHILD => {
                    self.touched_all = true;
                    self.set_root_child(ops[i + 2]);
                    i += 3;
                }
                other => {
                    self.touched_all = true;
                    eprintln!(
                        "[lintel] unknown opcode {other} at {i}, dropping the rest of tx {}",
                        tx.seq
                    );
                    break;
                }
            }
        }
        self.paint_dirty = true;
    }

    fn create(&mut self, tag: Tag, kind: Kind) {
        let yg = if kind == Kind::RawText {
            std::ptr::null_mut()
        } else {
            unsafe { yoga::YGNodeNew() }
        };
        let mut node = Node {
            tag,
            kind,
            yg,
            parent: None,
            children: Vec::new(),
            style: Style::default(),
            text: String::new(),
            text_ctx: None,
            layout: [0.0; 4],
            anim: AnimOverride::default(),
            world: Matrix::new_identity(),
            reported_layout: None,
            layer: false,
            scroll_offset: [0.0, 0.0],
            edit: (kind == Kind::TextInput).then(Box::default),
        };
        unsafe {
            // RN defaults that differ from Yoga's (useWebDefaults = false already gives flexShrink 0).
            if !yg.is_null() {
                yoga::YGNodeStyleSetAlignContent(yg, 1);
            }
            if kind == Kind::Text {
                let mut ctx = Box::new(TextCtx::default());
                yoga::YGNodeSetContext(yg, (&mut *ctx) as *mut TextCtx as *mut _);
                yoga::YGNodeSetMeasureFunc(yg, Some(crate::text::measure_text));
                yoga::YGNodeSetNodeType(yg, 1);
                node.text_ctx = Some(ctx);
            }
        }
        self.nodes.insert(tag, node);
    }

    fn is_text_like(&self, tag: Tag) -> bool {
        self.nodes
            .get(&tag)
            .is_some_and(|n| matches!(n.kind, Kind::Text | Kind::RawText))
    }

    /// The outermost Text above (or at) `tag`. Only that node takes part in Yoga layout.
    pub fn text_root(&self, mut tag: Tag) -> Option<Tag> {
        let mut found = None;
        while let Some(node) = self.nodes.get(&tag) {
            if matches!(node.kind, Kind::Text) {
                found = Some(tag);
            } else if node.kind != Kind::RawText {
                break;
            }
            match node.parent {
                Some(p) => tag = p,
                None => break,
            }
        }
        found
    }

    /// Lay out every text again (a font was registered).
    pub fn invalidate_text(&mut self) {
        let roots: Vec<Tag> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.kind == Kind::Text)
            .filter_map(|(&tag, _)| self.text_root(tag))
            .collect();
        self.dirty_text_roots.extend(roots);
        self.layout_dirty = true;
    }

    pub fn mark_text_dirty(&mut self, tag: Tag) {
        if let Some(root) = self.text_root(tag) {
            self.dirty_text_roots.insert(root);
            self.layout_dirty = true;
        }
    }

    /// Is `child` a real Yoga child of `parent`? Children of a Text are virtual spans.
    fn yoga_child(&self, parent: Tag, child: Tag) -> bool {
        !self.is_text_like(parent) && self.nodes.get(&child).is_some_and(|c| !c.yg.is_null())
    }

    fn insert(&mut self, parent: Tag, child: Tag, before: Option<Tag>) {
        // React may move an existing child: detach it first.
        if let Some(old) = self.nodes.get(&child).and_then(|c| c.parent) {
            self.remove(old, child);
        }
        let Some(p) = self.nodes.get(&parent) else {
            return;
        };
        let index = before
            .and_then(|b| p.children.iter().position(|&c| c == b))
            .unwrap_or(p.children.len());
        if self.yoga_child(parent, child) {
            let yg_index = p.children[..index]
                .iter()
                .filter(|&&c| self.yoga_child(parent, c))
                .count();
            unsafe { yoga::YGNodeInsertChild(p.yg, self.nodes[&child].yg, yg_index) };
        }
        self.nodes
            .get_mut(&parent)
            .unwrap()
            .children
            .insert(index, child);
        if let Some(c) = self.nodes.get_mut(&child) {
            c.parent = Some(parent);
        }
        self.mark_text_dirty(child);
        // An inline view changes the placeholders of the text that holds it.
        self.mark_text_dirty(parent);
        self.layout_dirty = true;
    }

    fn remove(&mut self, parent: Tag, child: Tag) {
        self.mark_text_dirty(child);
        self.mark_text_dirty(parent);
        if self.yoga_child(parent, child) {
            unsafe { yoga::YGNodeRemoveChild(self.nodes[&parent].yg, self.nodes[&child].yg) };
        }
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.retain(|&c| c != child);
        }
        if let Some(c) = self.nodes.get_mut(&child) {
            c.parent = None;
        }
        self.layout_dirty = true;
    }

    fn delete(&mut self, tag: Tag) {
        if tag == ROOT {
            return;
        }
        if let Some(p) = self.nodes.get(&tag).and_then(|n| n.parent) {
            self.mark_text_dirty(p);
        }
        if let Some(node) = self.nodes.remove(&tag) {
            if let Some(p) = node.parent {
                if let Some(pn) = self.nodes.get_mut(&p) {
                    pn.children.retain(|&c| c != tag);
                }
            }
            for c in &node.children {
                if let Some(cn) = self.nodes.get_mut(c) {
                    cn.parent = None;
                }
            }
            // YGNodeFree detaches the node from its Yoga parent and children.
            if !node.yg.is_null() {
                unsafe { yoga::YGNodeFree(node.yg) };
            }
            self.dirty_text_roots.remove(&tag);
        }
        self.layout_dirty = true;
    }

    fn set_root_child(&mut self, child: Tag) {
        for old in self.nodes[&ROOT].children.clone() {
            self.remove(ROOT, old);
        }
        if child != 0 {
            self.insert(ROOT, child, None);
        }
    }

    fn set_prop(&mut self, tag: Tag, pid: u32, v: Value, fx: &mut SideEffects) {
        let Some(node) = self.nodes.get_mut(&tag) else {
            return;
        };
        let yg = node.yg;
        let s = &mut node.style;
        let mut layout = !yg.is_null();
        let mut text = false;
        let mut input_text = false;
        unsafe {
            match pid {
                P_WIDTH if layout => yoga::set_width(yg, v.dim()),
                P_HEIGHT if layout => yoga::set_height(yg, v.dim()),
                P_MIN_WIDTH if layout => yoga::set_min_width(yg, v.dim()),
                P_MAX_WIDTH if layout => yoga::set_max_width(yg, v.dim()),
                P_MIN_HEIGHT if layout => yoga::set_min_height(yg, v.dim()),
                P_MAX_HEIGHT if layout => yoga::set_max_height(yg, v.dim()),
                P_FLEX if layout => {
                    yoga::YGNodeStyleSetFlex(yg, v.num().unwrap_or(yoga::UNDEFINED))
                }
                P_FLEX_GROW if layout => yoga::YGNodeStyleSetFlexGrow(yg, v.num().unwrap_or(0.0)),
                P_FLEX_SHRINK if layout => {
                    yoga::YGNodeStyleSetFlexShrink(yg, v.num().unwrap_or(0.0))
                }
                P_FLEX_BASIS if layout => yoga::set_flex_basis(
                    yg,
                    if matches!(v, Value::Null) {
                        Dim::Auto
                    } else {
                        v.dim()
                    },
                ),
                P_FLEX_DIRECTION if layout => yoga::YGNodeStyleSetFlexDirection(
                    yg,
                    yoga::enum_value("flexDirection", v.str()).unwrap_or(0),
                ),
                P_FLEX_WRAP if layout => yoga::YGNodeStyleSetFlexWrap(
                    yg,
                    yoga::enum_value("flexWrap", v.str()).unwrap_or(0),
                ),
                P_JUSTIFY_CONTENT if layout => yoga::YGNodeStyleSetJustifyContent(
                    yg,
                    yoga::enum_value("justifyContent", v.str()).unwrap_or(0),
                ),
                P_ALIGN_ITEMS if layout => yoga::YGNodeStyleSetAlignItems(
                    yg,
                    yoga::enum_value("alignItems", v.str()).unwrap_or(4),
                ),
                P_ALIGN_SELF if layout => yoga::YGNodeStyleSetAlignSelf(
                    yg,
                    yoga::enum_value("alignSelf", v.str()).unwrap_or(0),
                ),
                P_ALIGN_CONTENT if layout => yoga::YGNodeStyleSetAlignContent(
                    yg,
                    yoga::enum_value("alignContent", v.str()).unwrap_or(1),
                ),
                P_POSITION if layout => yoga::YGNodeStyleSetPositionType(
                    yg,
                    yoga::enum_value("position", v.str()).unwrap_or(1),
                ),
                P_TOP if layout => yoga::set_position(yg, edge::TOP, v.dim()),
                P_RIGHT if layout => yoga::set_position(yg, edge::RIGHT, v.dim()),
                P_BOTTOM if layout => yoga::set_position(yg, edge::BOTTOM, v.dim()),
                P_LEFT if layout => yoga::set_position(yg, edge::LEFT, v.dim()),
                P_START if layout => yoga::set_position(yg, edge::START, v.dim()),
                P_END if layout => yoga::set_position(yg, edge::END, v.dim()),
                P_MARGIN if layout => yoga::set_margin(yg, edge::ALL, v.dim()),
                P_MARGIN_TOP if layout => yoga::set_margin(yg, edge::TOP, v.dim()),
                P_MARGIN_RIGHT if layout => yoga::set_margin(yg, edge::RIGHT, v.dim()),
                P_MARGIN_BOTTOM if layout => yoga::set_margin(yg, edge::BOTTOM, v.dim()),
                P_MARGIN_LEFT if layout => yoga::set_margin(yg, edge::LEFT, v.dim()),
                P_MARGIN_HORIZONTAL if layout => yoga::set_margin(yg, edge::HORIZONTAL, v.dim()),
                P_MARGIN_VERTICAL if layout => yoga::set_margin(yg, edge::VERTICAL, v.dim()),
                P_PADDING if layout => yoga::set_padding(yg, edge::ALL, v.dim()),
                P_PADDING_TOP if layout => yoga::set_padding(yg, edge::TOP, v.dim()),
                P_PADDING_RIGHT if layout => yoga::set_padding(yg, edge::RIGHT, v.dim()),
                P_PADDING_BOTTOM if layout => yoga::set_padding(yg, edge::BOTTOM, v.dim()),
                P_PADDING_LEFT if layout => yoga::set_padding(yg, edge::LEFT, v.dim()),
                P_PADDING_HORIZONTAL if layout => yoga::set_padding(yg, edge::HORIZONTAL, v.dim()),
                P_PADDING_VERTICAL if layout => yoga::set_padding(yg, edge::VERTICAL, v.dim()),
                P_BORDER_WIDTH if layout => {
                    yoga::YGNodeStyleSetBorder(yg, edge::ALL, v.num().unwrap_or(yoga::UNDEFINED))
                }
                P_BORDER_TOP_WIDTH if layout => {
                    yoga::YGNodeStyleSetBorder(yg, edge::TOP, v.num().unwrap_or(yoga::UNDEFINED))
                }
                P_BORDER_RIGHT_WIDTH if layout => {
                    yoga::YGNodeStyleSetBorder(yg, edge::RIGHT, v.num().unwrap_or(yoga::UNDEFINED))
                }
                P_BORDER_BOTTOM_WIDTH if layout => {
                    yoga::YGNodeStyleSetBorder(yg, edge::BOTTOM, v.num().unwrap_or(yoga::UNDEFINED))
                }
                P_BORDER_LEFT_WIDTH if layout => {
                    yoga::YGNodeStyleSetBorder(yg, edge::LEFT, v.num().unwrap_or(yoga::UNDEFINED))
                }
                P_ASPECT_RATIO if layout => {
                    yoga::YGNodeStyleSetAspectRatio(yg, v.num().unwrap_or(yoga::UNDEFINED))
                }
                P_DISPLAY if layout => {
                    let d = yoga::enum_value("display", v.str()).unwrap_or(0);
                    s.display_none = d == 1;
                    yoga::YGNodeStyleSetDisplay(yg, d)
                }
                P_OVERFLOW if layout => {
                    let o = yoga::enum_value("overflow", v.str()).unwrap_or(0);
                    s.overflow_hidden = o != 0;
                    yoga::YGNodeStyleSetOverflow(yg, o)
                }
                P_GAP if layout => yoga::YGNodeStyleSetGap(
                    yg,
                    yoga::GUTTER_ALL,
                    v.num().unwrap_or(yoga::UNDEFINED),
                ),
                P_ROW_GAP if layout => yoga::YGNodeStyleSetGap(
                    yg,
                    yoga::GUTTER_ROW,
                    v.num().unwrap_or(yoga::UNDEFINED),
                ),
                P_COLUMN_GAP if layout => yoga::YGNodeStyleSetGap(
                    yg,
                    yoga::GUTTER_COLUMN,
                    v.num().unwrap_or(yoga::UNDEFINED),
                ),
                P_DIRECTION if layout => yoga::YGNodeStyleSetDirection(
                    yg,
                    yoga::enum_value("direction", v.str()).unwrap_or(0),
                ),
                _ => {
                    layout = false;
                    match pid {
                        P_BACKGROUND_COLOR => s.background = v.color(),
                        P_BORDER_COLOR => s.border_color = v.color().unwrap_or(Color::BLACK),
                        P_BORDER_TOP_COLOR => s.side_colors[0] = v.color(),
                        P_BORDER_RIGHT_COLOR => s.side_colors[1] = v.color(),
                        P_BORDER_BOTTOM_COLOR => s.side_colors[2] = v.color(),
                        P_BORDER_LEFT_COLOR => s.side_colors[3] = v.color(),
                        P_SHADOW_COLOR => s.shadow.color = v.color(),
                        P_SHADOW_OPACITY => s.shadow.opacity = v.num(),
                        P_SHADOW_RADIUS => s.shadow.radius = v.num().unwrap_or(0.0).max(0.0),
                        P_SHADOW_OFFSET_X => s.shadow.offset[0] = v.num().unwrap_or(0.0),
                        P_SHADOW_OFFSET_Y => s.shadow.offset[1] = v.num().unwrap_or(0.0),
                        P_BORDER_RADIUS => s.radius = v.num().unwrap_or(0.0),
                        P_BORDER_TOP_LEFT_RADIUS => s.corner_radius[0] = v.num(),
                        P_BORDER_TOP_RIGHT_RADIUS => s.corner_radius[1] = v.num(),
                        P_BORDER_BOTTOM_RIGHT_RADIUS => s.corner_radius[2] = v.num(),
                        P_BORDER_BOTTOM_LEFT_RADIUS => s.corner_radius[3] = v.num(),
                        P_OPACITY => s.opacity = v.num().unwrap_or(1.0),
                        P_TRANSFORM => {
                            s.transform = match v {
                                Value::Transform(t) => t,
                                _ => Vec::new(),
                            }
                        }
                        P_Z_INDEX => s.z_index = v.num().unwrap_or(0.0) as i32,
                        P_POINTER_EVENTS => {
                            s.pointer_events = match v.str() {
                                Some("none") => PointerEvents::None,
                                Some("box-none") => PointerEvents::BoxNone,
                                Some("box-only") => PointerEvents::BoxOnly,
                                _ => PointerEvents::Auto,
                            }
                        }
                        P_COLOR => (s.text.color, text) = (v.color(), true),
                        P_FONT_FAMILY => {
                            (s.text.font_family, text) = (v.str().map(String::from), true)
                        }
                        P_FONT_SIZE => (s.text.font_size, text) = (v.num(), true),
                        P_FONT_WEIGHT => {
                            s.text.font_weight = v.str().map(|w| match w {
                                "bold" => 700,
                                "normal" => 400,
                                n => n.parse().unwrap_or(400),
                            });
                            text = true;
                        }
                        P_FONT_STYLE => {
                            (s.text.italic, text) = (v.str().map(|x| x == "italic"), true)
                        }
                        P_LINE_HEIGHT => (s.text.line_height, text) = (v.num(), true),
                        P_LETTER_SPACING => (s.text.letter_spacing, text) = (v.num(), true),
                        P_TEXT_ALIGN => {
                            (s.text.text_align, text) = (v.str().map(String::from), true)
                        }
                        P_TEXT_DECORATION_LINE => {
                            (s.text.decoration, text) = (v.str().map(String::from), true)
                        }
                        P_NUMBER_OF_LINES => {
                            s.text.number_of_lines =
                                v.num().filter(|n| *n > 0.0).map(|n| n as usize);
                            text = true;
                        }
                        P_ELLIPSIZE_MODE => {
                            (s.text.ellipsize, text) = (v.str().map(String::from), true)
                        }
                        P_SOURCE => {
                            s.source = v.str().map(String::from);
                            if let Some(uri) = &s.source {
                                if node.kind == Kind::Image {
                                    fx.image_requests.push((tag, uri.clone()));
                                }
                            }
                            if node.kind == Kind::Video {
                                fx.media_props.push(tag);
                            }
                        }
                        P_RESIZE_MODE => {
                            s.resize_mode = match v.str() {
                                Some("contain") => ResizeMode::Contain,
                                Some("stretch") => ResizeMode::Stretch,
                                Some("center") => ResizeMode::Center,
                                Some("repeat") => ResizeMode::Repeat,
                                _ => ResizeMode::Cover,
                            };
                            if node.kind == Kind::Lottie {
                                fx.media_props.push(tag);
                            }
                        }
                        P_LINEAR_GRADIENT => s.gradient = v.str().and_then(Gradient::parse),
                        P_BLUR_RADIUS => s.image_filter.blur_radius = v.num().unwrap_or(0.0),
                        P_IMAGE_FILTER => s.image_filter.set_json(v.str()),
                        P_BACKDROP_FILTER => s.backdrop = v.str().and_then(Backdrop::parse),
                        P_SVG_XML => {
                            if let Some(xml) = v.str() {
                                fx.svg_sources.push((tag, xml.to_string()));
                            }
                        }
                        P_RIVE_SOURCE => {
                            if let Some(json) = v.str() {
                                fx.rive_sources.push((tag, json.to_string()));
                            }
                        }
                        P_GL_CONTEXT => s.gl_context = v.num().unwrap_or(0.0) as u32,
                        P_WEB_CONFIG => {
                            if let Some(json) = v.str() {
                                fx.web_configs.push((tag, json.to_string()));
                            }
                        }
                        P_ANIMATION_JSON => {
                            if let Some(json) = v.str() {
                                fx.lottie_sources.push((tag, json.to_string()));
                            }
                        }
                        P_SPEED => {
                            s.speed = v.num().unwrap_or(1.0) as f64;
                            fx.media_props.push(tag);
                        }
                        P_AUTO_PLAY => {
                            s.auto_play = v.bool();
                            fx.media_props.push(tag);
                        }
                        P_TINT_COLOR => s.tint = v.color(),
                        P_PAUSED => {
                            s.paused = v.bool();
                            fx.media_props.push(tag);
                        }
                        P_MUTED => {
                            s.muted = v.bool();
                            fx.media_props.push(tag);
                        }
                        P_VOLUME => {
                            s.volume = v.num().unwrap_or(1.0);
                            fx.media_props.push(tag);
                        }
                        P_LOOP => {
                            s.looping = v.bool();
                            fx.media_props.push(tag);
                        }
                        P_NETWORK_CACHING => s.network_caching_ms = v.num().filter(|n| *n >= 0.0),
                        P_VIDEO_ASPECT_RATIO => s.video_aspect = v.num().filter(|n| *n > 0.0),
                        P_PROGRESS_UPDATE_INTERVAL => {
                            s.progress_interval_ms = v.num().unwrap_or(250.0);
                            fx.media_props.push(tag);
                        }
                        P_HORIZONTAL => s.horizontal = v.bool(),
                        P_SCROLL_ENABLED => s.scroll_enabled = !matches!(v, Value::Bool(false)),
                        // A selection that JS controls (the `selection` prop).
                        P_SELECTION_START | P_SELECTION_END if node.edit.is_some() => {
                            let e = node.edit.as_mut().unwrap();
                            let i = v.num().unwrap_or(0.0).max(0.0) as usize;
                            if pid == P_SELECTION_START {
                                e.anchor = i;
                            } else {
                                e.focus = i;
                            }
                            e.clamp();
                        }
                        P_MOST_RECENT_EVENT_COUNT if node.edit.is_some() => {
                            node.edit.as_mut().unwrap().js_count = v.num().unwrap_or(0.0) as u32
                        }
                        // JS's value (a controlled input, or a change from JS): it wins unless
                        // the person typed after the value JS saw (React Native's event count).
                        P_TEXT if node.edit.is_some() => {
                            let e = node.edit.as_mut().unwrap();
                            let text = v.str().unwrap_or("");
                            if e.js_count >= e.event_count && e.value != text {
                                e.value = text.to_string();
                                // As a browser input: the caret goes to the end.
                                e.anchor = e.len();
                                e.focus = e.anchor;
                                input_text = true;
                            }
                        }
                        P_PLACEHOLDER if node.edit.is_some() => {
                            node.edit.as_mut().unwrap().placeholder =
                                v.str().unwrap_or("").to_string();
                            input_text = true;
                        }
                        P_PLACEHOLDER_TEXT_COLOR => {
                            s.input.placeholder_color = v.color();
                            input_text = true;
                        }
                        P_MAX_LENGTH => {
                            s.input.max_length = v.num().filter(|n| *n >= 0.0).map(|n| n as usize)
                        }
                        P_SECURE_TEXT_ENTRY => {
                            s.input.secure = v.bool();
                            input_text = true;
                        }
                        P_BLUR_ON_SUBMIT => {
                            s.input.blur_on_submit = match v {
                                Value::Bool(b) => Some(b),
                                _ => None,
                            }
                        }
                        P_EDITABLE => s.input.editable = !matches!(v, Value::Bool(false)),
                        P_MULTILINE => s.input.multiline = v.bool(),
                        P_SELECTION_COLOR => s.input.selection_color = v.color(),
                        P_CURSOR_COLOR => s.input.cursor_color = v.color(),
                        P_ON_LAYOUT => s.on_layout = v.bool(),
                        P_ON_HOVER => s.on_hover = v.bool(),
                        P_ON_WHEEL => s.on_wheel = v.bool(),
                        P_ON_TEXT_LAYOUT => s.on_text_layout = v.bool(),
                        _ => {}
                    }
                }
            }
        }
        if layout {
            self.layout_dirty = true;
        }
        if text {
            self.mark_text_dirty(tag);
        }
        if input_text {
            if let Some(child) = self.input_text_child(tag) {
                self.mark_text_dirty(child);
            }
        }
    }

    /// The Text child of a TextInput: it draws the input's text with its style.
    pub fn input_text_child(&self, tag: Tag) -> Option<Tag> {
        self.nodes.get(&tag)?.children.iter().copied().find(|c| {
            self.nodes
                .get(c)
                .is_some_and(|n| n.kind == Kind::Text && n.text_ctx.is_some())
        })
    }

    /// Run Yoga and copy the results into the nodes. Returns the tags whose layout changed.
    pub fn layout(&mut self, fonts: &crate::text::Fonts) -> Vec<Tag> {
        for root in self.dirty_text_roots.drain().collect::<Vec<_>>() {
            crate::text::rebuild(self, root, fonts);
        }
        // An inline view (a View in a Text) is a Yoga root of its own, with no size limit. Its
        // size is the size of its placeholder, so lay it out before the main layout, and build
        // the paragraph again when that size changed. Deepest first: an inline view can hold a
        // text with inline views.
        let mut inline: Vec<(usize, Tag, Tag)> = self
            .nodes
            .values()
            .filter(|n| !n.yg.is_null() && !matches!(n.kind, Kind::Text | Kind::RawText))
            .filter(|n| n.parent.is_some_and(|p| self.is_text_like(p)))
            .filter_map(|n| Some((self.depth(n.tag), n.tag, self.text_root(n.parent?)?)))
            .collect();
        inline.sort_by(|a, b| b.0.cmp(&a.0));
        for &(_, tag, root) in &inline {
            let yg = self.nodes[&tag].yg;
            let size = |yg| unsafe {
                [
                    yoga::YGNodeLayoutGetWidth(yg),
                    yoga::YGNodeLayoutGetHeight(yg),
                ]
            };
            let before = size(yg);
            unsafe { yoga::YGNodeCalculateLayout(yg, f32::NAN, f32::NAN, 1) };
            if size(yg) != before {
                crate::text::rebuild(self, root, fonts);
            }
        }
        unsafe { yoga::YGNodeCalculateLayout(self.root_yg, self.width, self.height, 1) };
        self.layout_dirty = false;
        let mut changed = Vec::new();
        for node in self.nodes.values_mut() {
            if node.yg.is_null() || !unsafe { yoga::YGNodeGetHasNewLayout(node.yg) } {
                continue;
            }
            unsafe {
                node.layout = [
                    yoga::YGNodeLayoutGetLeft(node.yg),
                    yoga::YGNodeLayoutGetTop(node.yg),
                    yoga::YGNodeLayoutGetWidth(node.yg),
                    yoga::YGNodeLayoutGetHeight(node.yg),
                ];
                yoga::YGNodeSetHasNewLayout(node.yg, false);
            }
            if node.kind == Kind::Text {
                if let Some(ctx) = node.text_ctx.as_mut() {
                    ctx.layout_for_paint(node.yg, node.layout[2]);
                }
            }
            changed.push(node.tag);
        }
        // Inline views go where the paragraph put their placeholders (in the text root's space;
        // paint and hit test draw them from there).
        let roots: HashSet<Tag> = inline.iter().map(|&(_, _, root)| root).collect();
        for root in roots {
            let Some(node) = self.nodes.get(&root) else {
                continue;
            };
            let Some(p) = node.text_ctx.as_ref().and_then(|c| c.paragraph.as_ref()) else {
                continue;
            };
            let (ox, oy) = crate::text::content_origin(node.yg);
            let rects = p.get_rects_for_placeholders();
            for (tag, b) in crate::text::inline_views(self, root).into_iter().zip(rects) {
                let v = self.nodes.get_mut(&tag).unwrap();
                let place = [
                    ox + b.rect.left,
                    oy + b.rect.top,
                    b.rect.width(),
                    b.rect.height(),
                ];
                if v.layout != place {
                    v.layout = place;
                    changed.push(tag);
                }
            }
        }
        changed
    }

    fn depth(&self, mut tag: Tag) -> usize {
        let mut depth = 0;
        while let Some(p) = self.nodes.get(&tag).and_then(|n| n.parent) {
            depth += 1;
            tag = p;
        }
        depth
    }

    /// Children in paint order (zIndex, then document order).
    pub fn paint_order(&self, tag: Tag) -> Vec<Tag> {
        let mut kids = self.nodes[&tag].children.clone();
        kids.sort_by_key(|c| self.nodes.get(c).map_or(0, |n| n.style.z_index));
        kids
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        for node in self.nodes.values() {
            if !node.yg.is_null() {
                unsafe { yoga::YGNodeFree(node.yg) };
            }
        }
    }
}
