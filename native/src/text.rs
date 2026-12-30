//! Text: nested spans → one SkParagraph per text root, and the Yoga measure function.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use skia_safe::{
    font_style::{Slant, Weight, Width},
    textlayout::{
        FontCollection, Paragraph, ParagraphBuilder, ParagraphStyle, PlaceholderAlignment,
        PlaceholderStyle, TextAlign, TextBaseline, TextDecoration, TextStyle as SkTextStyle,
        TypefaceFontProvider,
    },
    Color, FontMgr, FontStyle, Paint, Typeface,
};

use crate::scene::{Kind, Scene, Tag, TextStyle};
use crate::yoga::{self, measure_mode, NodeRef, Size};

/// Families tried when a span sets no fontFamily, per OS. CJK order is open decision §9.4.
#[cfg(target_os = "linux")]
const DEFAULT_FAMILIES: &[&str] = &["Noto Sans", "Noto Sans CJK TC", "DejaVu Sans", "sans-serif"];
#[cfg(target_os = "windows")]
const DEFAULT_FAMILIES: &[&str] = &["Segoe UI", "Microsoft JhengHei UI", "Arial"];
#[cfg(target_os = "macos")]
const DEFAULT_FAMILIES: &[&str] = &["Helvetica Neue", "PingFang TC", "Helvetica"];
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
const DEFAULT_FAMILIES: &[&str] = &["sans-serif"];

/// Font lookup for SkParagraph.
///
/// `FontCollection` resolves a family through `SkFontMgr::matchFamily`, which with fontconfig
/// builds a style set from every installed font: about 220 ms per new (family list, style) on a
/// machine with 2700 fonts. `matchFamilyStyle` takes 1–5 ms. So the host resolves each
/// (family, style) once with `matchFamilyStyle` and registers the result in a
/// `TypefaceFontProvider`, which the collection asks before the system manager. The system
/// manager stays as the default manager for per-character fallback (CJK, Thai, emoji), which is
/// fast. The scheme is the same on all platforms.
pub struct Fonts {
    pub collection: FontCollection,
    system: FontMgr,
    cache: RefCell<FontCache>,
}

struct FontCache {
    provider: TypefaceFontProvider,
    /// (family, weight, width, slant) already asked.
    seen: HashSet<(String, i32, i32, Slant)>,
    /// Families the system font manager matched in some style, and app fonts.
    resolved: HashSet<String>,
    /// App font families (register) and their faces: the provider alone serves them, in every
    /// style, as RN finds a font by name and ignores fontWeight there (FA6 Solid is weight 900,
    /// and its icons ask for 400).
    app: HashMap<String, Vec<Typeface>>,
}

impl Fonts {
    pub fn new() -> Fonts {
        let system = FontMgr::new();
        let provider = TypefaceFontProvider::new();
        let mut collection = FontCollection::new();
        collection.set_asset_font_manager(Some(FontMgr::from(provider.clone())));
        collection.set_default_font_manager(system.clone(), None);
        collection.enable_font_fallback();
        Fonts {
            collection,
            system,
            cache: RefCell::new(FontCache {
                provider,
                seen: HashSet::new(),
                resolved: HashSet::new(),
                app: HashMap::new(),
            }),
        }
    }

    /// Register a font file (TTF/OTF/collection: every face in it) under `family`, as an app font
    /// (react-native-vector-icons, Google Fonts). It wins over a system font of the same name.
    /// With `replace`, the file takes the place of the family's earlier faces (a project font
    /// loaded again with another file, as a browser `FontFace` replaced under the same name);
    /// without it, the faces are added (several files of one family). Empty data with `replace`
    /// removes the family's app faces (`fonts.delete` of the last face).
    pub fn register(&mut self, family: &str, data: &[u8], replace: bool) -> Result<u32, String> {
        let mut faces = Vec::new();
        // A collection (TTC) holds several faces; a plain file has index 0 only.
        while let Some(tf) = self.system.new_from_bytes(data, faces.len() as u32) {
            faces.push(tf);
        }
        let remove = replace && data.is_empty();
        if faces.is_empty() && !remove {
            return Err(format!("no font face in the data for '{family}'"));
        }
        let added = faces.len() as u32;
        let c = self.cache.get_mut();
        let replaced = replace && c.app.remove(family).is_some();
        // Text that used the family before it was registered made the system match it (with
        // fontconfig, a substitute) under that name, and that face would win over the app font.
        let matched_before = !c.app.contains_key(family) && c.seen.iter().any(|k| k.0 == family);
        if replaced || matched_before {
            // A typeface provider cannot drop a face: make a new one with the other app fonts.
            // The system matches are asked again when a paragraph needs them.
            c.provider = TypefaceFontProvider::new();
            for (name, list) in &c.app {
                for tf in list {
                    c.provider
                        .register_typeface(tf.clone(), Some(name.as_str()));
                }
            }
            c.seen.clear();
            self.collection
                .set_asset_font_manager(Some(FontMgr::from(c.provider.clone())));
        }
        if remove {
            // The family resolves again from the system, if it has one.
            c.resolved.remove(family);
        } else {
            for tf in &faces {
                c.provider.register_typeface(tf.clone(), Some(family));
            }
            c.resolved.insert(family.to_string());
            c.app.entry(family.to_string()).or_default().extend(faces);
        }
        // Paragraphs built before cached their (failed) match for this family.
        self.collection.clear_caches();
        Ok(added)
    }

    /// The faces of an app font family (register), for other users of fonts (SVG text).
    pub fn app_faces(&self, family: &str) -> Option<Vec<Typeface>> {
        self.cache.borrow().app.get(family).cloned()
    }

    /// Register `families` in `style` before a paragraph uses them, and return the families
    /// that resolved. Must run before the paragraph is built: the collection caches its match
    /// per (family list, style).
    fn resolve<'a>(&self, families: &[&'a str], style: FontStyle) -> Vec<&'a str> {
        let mut c = self.cache.borrow_mut();
        for f in families {
            let key = (
                f.to_string(),
                *style.weight(),
                *style.width(),
                style.slant(),
            );
            if c.seen.contains(&key) || c.app.contains_key(*f) {
                continue;
            }
            if let Some(tf) = self.system.match_family_style(f, style) {
                c.provider.register_typeface(tf, Some(*f));
                c.resolved.insert(f.to_string());
            }
            c.seen.insert(key);
        }
        families
            .iter()
            .copied()
            .filter(|f| c.resolved.contains(*f))
            .collect()
    }
}

#[derive(Default)]
pub struct TextCtx {
    pub paragraph: Option<Paragraph>,
    /// Width the paragraph was last laid out with.
    pub laid_out_width: f32,
}

impl TextCtx {
    pub fn layout_for_paint(&mut self, _yg: NodeRef, width: f32) {
        if let Some(p) = self.paragraph.as_mut() {
            if (self.laid_out_width - width).abs() > 0.01 {
                p.layout(width);
                self.laid_out_width = width;
            }
        }
    }
}

pub extern "C" fn measure_text(
    node: NodeRef,
    width: f32,
    wmode: i32,
    _height: f32,
    _hmode: i32,
) -> Size {
    let ctx = unsafe { &mut *(yoga::YGNodeGetContext(node) as *mut TextCtx) };
    let Some(p) = ctx.paragraph.as_mut() else {
        return Size::default();
    };
    let avail = if wmode == measure_mode::UNDEFINED || width.is_nan() {
        f32::INFINITY
    } else {
        width
    };
    p.layout(avail);
    ctx.laid_out_width = avail;
    // A paragraph without text (only inline views, or nothing) reports -FLT_MAX.
    let w = if wmode == measure_mode::EXACTLY {
        width
    } else {
        p.longest_line().max(0.0).ceil().min(avail)
    };
    Size {
        width: w,
        height: p.height().ceil(),
    }
}

/// Merge `child` over `base`, as nested RN Text spans inherit.
fn inherit(base: &TextStyle, child: &TextStyle) -> TextStyle {
    TextStyle {
        color: child.color.or(base.color),
        font_family: child
            .font_family
            .clone()
            .or_else(|| base.font_family.clone()),
        font_size: child.font_size.or(base.font_size),
        font_weight: child.font_weight.or(base.font_weight),
        italic: child.italic.or(base.italic),
        line_height: child.line_height.or(base.line_height),
        letter_spacing: child.letter_spacing.or(base.letter_spacing),
        text_align: child.text_align.clone().or_else(|| base.text_align.clone()),
        decoration: child.decoration.clone().or_else(|| base.decoration.clone()),
        number_of_lines: base.number_of_lines,
        ellipsize: base.ellipsize.clone(),
    }
}

fn sk_style(s: &TextStyle, fonts: &Fonts) -> SkTextStyle {
    let mut ts = SkTextStyle::new();
    let size = s.font_size.unwrap_or(14.0);
    ts.set_font_size(size);
    ts.set_color(s.color.unwrap_or(Color::BLACK));
    let slant = if s.italic == Some(true) {
        Slant::Italic
    } else {
        Slant::Upright
    };
    let style = FontStyle::new(
        Weight::from(s.font_weight.unwrap_or(400)),
        Width::NORMAL,
        slant,
    );
    ts.set_font_style(style);
    // A CSS-style list ("Noto Sans TC", Arial, sans-serif), as on web and Electron
    let mut families: Vec<&str> = s
        .font_family
        .as_deref()
        .into_iter()
        .flat_map(|list| list.split(','))
        .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\''))
        .filter(|f| !f.is_empty())
        .collect();
    families.extend(DEFAULT_FAMILIES);
    ts.set_font_families(&fonts.resolve(&families, style));
    if let Some(lh) = s.line_height {
        ts.set_height_override(true);
        ts.set_height(lh / size);
    }
    if let Some(ls) = s.letter_spacing {
        ts.set_letter_spacing(ls);
    }
    match s.decoration.as_deref() {
        Some("underline") => ts.set_decoration_type(TextDecoration::UNDERLINE),
        Some("line-through") => ts.set_decoration_type(TextDecoration::LINE_THROUGH),
        Some("underline line-through") => {
            ts.set_decoration_type(TextDecoration::UNDERLINE | TextDecoration::LINE_THROUGH)
        }
        _ => {}
    };
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_color(s.color.unwrap_or(Color::BLACK));
    ts.set_foreground_paint(&paint);
    ts
}

fn push_spans(scene: &Scene, tag: Tag, style: &TextStyle, fonts: &Fonts, b: &mut ParagraphBuilder) {
    let node = &scene.nodes[&tag];
    match node.kind {
        Kind::RawText => {
            b.add_text(&node.text);
        }
        Kind::Text => {
            let merged = inherit(style, &node.style.text);
            b.push_style(&sk_style(&merged, fonts));
            for c in &node.children {
                if scene.nodes.contains_key(c) {
                    push_spans(scene, *c, &merged, fonts, b);
                }
            }
            b.pop();
        }
        // An inline view (a View in a Text): a placeholder of the size that Yoga gave it
        // (Scene::layout lays it out first). Its bottom rests on the baseline, as on iOS and
        // Android.
        _ if !node.yg.is_null() => {
            let (w, h) = unsafe {
                (
                    yoga::YGNodeLayoutGetWidth(node.yg),
                    yoga::YGNodeLayoutGetHeight(node.yg),
                )
            };
            let (w, h) = (w.max(0.0), h.max(0.0));
            b.add_placeholder(&PlaceholderStyle::new(
                w,
                h,
                PlaceholderAlignment::Baseline,
                TextBaseline::Alphabetic,
                h,
            ));
        }
        _ => {}
    }
}

/// The text of a TextInput's Text child (`root`): the input's value (dots for a secure entry)
/// and a zero-width space after it, so the caret has a glyph after the last character and on the
/// line after a final newline; or the placeholder in its colour. An IME composition is drawn
/// underlined at its place, in place of the placeholder when the value is empty.
fn push_input(scene: &Scene, input: Tag, root: Tag, fonts: &Fonts, b: &mut ParagraphBuilder) {
    let node = &scene.nodes[&input];
    let Some(edit) = node.edit.as_deref() else {
        return;
    };
    let props = node.style.input;
    let style = inherit(&TextStyle::default(), &scene.nodes[&root].style.text);
    let preedit = scene.preedit.as_ref().filter(|p| p.root == root);
    if edit.value.is_empty() && preedit.is_none() && !edit.placeholder.is_empty() {
        let placeholder = TextStyle {
            color: props.placeholder_color.or(style.color),
            ..style
        };
        b.push_style(&sk_style(&placeholder, fonts));
        b.add_text(&edit.placeholder);
        b.pop();
        return;
    }
    let value = if props.secure {
        // One dot per UTF-16 unit, so the indices stay those of the value.
        "\u{2022}".repeat(edit.len())
    } else {
        edit.value.clone()
    };
    b.push_style(&sk_style(&style, fonts));
    match preedit {
        Some(p) => {
            let split = byte_index(&value, p.at);
            b.add_text(&value[..split]);
            let underlined = TextStyle {
                decoration: Some("underline".into()),
                ..style.clone()
            };
            b.push_style(&sk_style(&underlined, fonts));
            b.add_text(&p.text);
            b.pop();
            b.add_text(&value[split..]);
        }
        None => {
            b.add_text(&value);
        }
    }
    b.add_text("\u{200B}");
    b.pop();
}

/// Byte index of the UTF-16 index `i` in `s` (the end when `i` is past it).
pub fn byte_index(s: &str, i: usize) -> usize {
    let mut n = 0;
    for (b, c) in s.char_indices() {
        if n >= i {
            return b;
        }
        n += c.len_utf16();
    }
    s.len()
}

/// The inline views of a text root, in the order of their placeholders.
pub fn inline_views(scene: &Scene, root: Tag) -> Vec<Tag> {
    fn walk(scene: &Scene, tag: Tag, out: &mut Vec<Tag>) {
        for c in &scene.nodes[&tag].children {
            match scene.nodes.get(c).map(|n| n.kind) {
                Some(Kind::Text) => walk(scene, *c, out),
                Some(Kind::RawText) | None => {}
                Some(_) => out.push(*c),
            }
        }
    }
    let mut out = Vec::new();
    if scene.nodes.contains_key(&root) {
        walk(scene, root, &mut out);
    }
    out
}

/// Where a text node draws its paragraph: inside its border and padding.
pub fn content_origin(yg: NodeRef) -> (f32, f32) {
    unsafe {
        (
            yoga::YGNodeLayoutGetBorder(yg, yoga::edge::LEFT)
                + yoga::YGNodeLayoutGetPadding(yg, yoga::edge::LEFT),
            yoga::YGNodeLayoutGetBorder(yg, yoga::edge::TOP)
                + yoga::YGNodeLayoutGetPadding(yg, yoga::edge::TOP),
        )
    }
}

/// Build the paragraph of a text root again and mark its Yoga node dirty.
pub fn rebuild(scene: &mut Scene, root: Tag, fonts: &Fonts) {
    let Some(node) = scene.nodes.get(&root) else {
        return;
    };
    let ts = &node.style.text;
    let mut ps = ParagraphStyle::new();
    ps.set_text_align(match ts.text_align.as_deref() {
        Some("center") => TextAlign::Center,
        Some("right") => TextAlign::Right,
        Some("justify") => TextAlign::Justify,
        _ => TextAlign::Left,
    });
    if let Some(n) = ts.number_of_lines {
        ps.set_max_lines(n);
        if ts.ellipsize.as_deref() != Some("clip") {
            ps.set_ellipsis("\u{2026}");
        }
    }
    let base = TextStyle::default();
    ps.set_text_style(&sk_style(&inherit(&base, ts), fonts));
    let mut b = ParagraphBuilder::new(&ps, &fonts.collection);
    match node
        .parent
        .filter(|p| scene.nodes[p].kind == Kind::TextInput)
    {
        Some(input) => push_input(scene, input, root, fonts, &mut b),
        None => push_spans(scene, root, &base, fonts, &mut b),
    }
    let paragraph = b.build();
    let node = scene.nodes.get_mut(&root).unwrap();
    if let Some(ctx) = node.text_ctx.as_mut() {
        ctx.paragraph = Some(paragraph);
        ctx.laid_out_width = -1.0;
    }
    unsafe { yoga::YGNodeMarkDirty(node.yg) };
}

/// Line metrics for onTextLayout: (x, y, width, height, ascent, descent, text).
pub fn line_metrics(scene: &Scene, tag: Tag) -> Vec<([f64; 6], String)> {
    let Some(node) = scene.nodes.get(&tag) else {
        return Vec::new();
    };
    let Some(p) = node.text_ctx.as_ref().and_then(|c| c.paragraph.as_ref()) else {
        return Vec::new();
    };
    // SkParagraph line metrics index the text in UTF-16 units (checked with CJK text).
    let utf16: Vec<u16> = collect_text(scene, tag).encode_utf16().collect();
    p.get_line_metrics()
        .iter()
        .map(|m| {
            let end = m.end_index.min(utf16.len());
            let start = m.start_index.min(end);
            let text = String::from_utf16_lossy(&utf16[start..end]);
            (
                [
                    m.left,
                    m.baseline - m.ascent,
                    m.width,
                    m.height,
                    m.ascent,
                    m.descent,
                ],
                text,
            )
        })
        .collect()
}

fn collect_text(scene: &Scene, tag: Tag) -> String {
    let node = &scene.nodes[&tag];
    match node.kind {
        Kind::RawText => node.text.clone(),
        // SkParagraph counts a placeholder as one object replacement character.
        Kind::Text => node
            .children
            .iter()
            .filter(|c| scene.nodes.contains_key(c))
            .map(|c| collect_text(scene, *c))
            .collect(),
        _ => "\u{FFFC}".to_string(),
    }
}
