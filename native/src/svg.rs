//! `Svg` nodes: SVG text from react-native-svg's elements (JS: src/svg/), drawn by Skia's SVG
//! module. The document is parsed when its text changes; each paint replays a picture recorded
//! at the node's current size, so a still SVG costs one picture draw per frame.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use skia_safe::{
    font_style::Slant,
    resources::{self, NativeResourceProvider, ResourceProvider},
    svg::Dom,
    textlayout::TypefaceFontProvider,
    Canvas, ClipOp, Data, FontMgr, FontStyle, Picture, PictureRecorder, Rect, Typeface,
};

use crate::scene::Tag;
use crate::text::Fonts;

/// The family of SVG text that sets none (Skia's initial `font-family`).
const INITIAL_FAMILY: &str = "Sans";

/// Fonts for SVG text.
///
/// Skia's SVG text asks the font manager for the family of each text element
/// (`legacyMakeTypeface`), and fontconfig takes about 1 ms a match: about 18 ms for the labels of
/// one chart, on each animation frame. So a document gets a `TypefaceFontProvider` that holds the
/// faces the system manager matched for each (family, weight, slant), matched once. The provider
/// has no per-character fallback: a document with a character that its families' faces lack
/// (Arabic, Thai, emoji, ...) gets the system manager, slower but with fallback.
struct SvgFonts {
    system: FontMgr,
    provider: TypefaceFontProvider,
    /// (family, weight, italic) already matched.
    seen: HashSet<(String, i32, bool)>,
    /// The regular face of each family in the provider, for the coverage check.
    regular: HashMap<String, Typeface>,
}

impl SvgFonts {
    fn new() -> SvgFonts {
        let mut fonts = SvgFonts {
            system: FontMgr::new(),
            provider: TypefaceFontProvider::new(),
            seen: HashSet::new(),
            regular: HashMap::new(),
        };
        // The first family is the provider's answer for a family it lacks, as the system
        // manager answers an unknown family with its default.
        fonts.add(INITIAL_FAMILY, 400, false, None);
        fonts
    }

    /// Match `family` in a style once and add the face to the provider. An app font family
    /// (Fonts::register) gives its own faces in every style, as in paragraphs.
    fn add(&mut self, family: &str, weight: i32, italic: bool, app: Option<&[Typeface]>) {
        if !self.seen.insert((family.to_string(), weight, italic)) {
            return;
        }
        if let Some(faces) = app {
            for face in faces {
                self.provider.register_typeface(face.clone(), Some(family));
            }
            self.regular
                .entry(family.to_string())
                .or_insert_with(|| faces[0].clone());
            return;
        }
        let slant = if italic {
            Slant::Italic
        } else {
            Slant::Upright
        };
        let style = FontStyle::new(weight.into(), skia_safe::font_style::Width::NORMAL, slant);
        if let Some(face) = self.system.legacy_make_typeface(Some(family), style) {
            self.provider.register_typeface(face.clone(), Some(family));
            if weight == 400 && !italic {
                self.regular.insert(family.to_string(), face);
            }
        }
    }

    /// The font manager for a document: the provider, after it has every (family, weight, slant)
    /// the document names, when their faces have every character of the document; else the
    /// system manager.
    fn for_document(&mut self, xml: &str, fonts: &Fonts) -> FontMgr {
        let mut families: Vec<String> = property_values(xml, "font-family")
            .iter()
            // Skia keeps the first name of a list.
            .map(|v| v.split(',').next().unwrap_or_default().to_string())
            .collect();
        families.push(INITIAL_FAMILY.to_string());
        families.sort();
        families.dedup();
        let mut weights: Vec<i32> = property_values(xml, "font-weight")
            .iter()
            .filter_map(|v| match v.trim() {
                "normal" => Some(400),
                "bold" => Some(700),
                "bolder" => Some(800),
                "lighter" => Some(300),
                n => n.parse().ok(),
            })
            .collect();
        weights.extend([400, 700]);
        let italic = property_values(xml, "font-style")
            .iter()
            .any(|v| matches!(v.trim(), "italic" | "oblique"));
        for family in &families {
            let app = fonts.app_faces(family);
            for &weight in &weights {
                for slant in [false, italic] {
                    self.add(family, weight, slant, app.as_deref());
                }
            }
        }
        let faces: Vec<&Typeface> = families
            .iter()
            .filter_map(|f| self.regular.get(f))
            .collect();
        let mut chars: Vec<char> = xml.chars().filter(|c| !c.is_ascii()).collect();
        chars.sort_unstable();
        chars.dedup();
        let covered = chars.iter().all(|&c| {
            faces
                .iter()
                .all(|face| face.unichar_to_glyph(c as i32) != 0)
        });
        if covered && faces.len() == families.len() {
            FontMgr::from(self.provider.clone())
        } else {
            self.system.clone()
        }
    }
}

/// The values of a presentation property in SVG text, as attributes (`name="v"`) and in style
/// attributes (`name:v`), with the XML entities the serializer writes decoded.
fn property_values(xml: &str, name: &str) -> Vec<String> {
    let mut values = Vec::new();
    for (at, _) in xml.match_indices(name) {
        let rest = xml[at + name.len()..].trim_start();
        let value = if let Some(rest) = rest.strip_prefix('=') {
            let rest = rest.trim_start();
            let Some(quote) = rest.chars().next().filter(|q| *q == '"' || *q == '\'') else {
                continue;
            };
            rest[1..].split(quote).next()
        } else if let Some(rest) = rest.strip_prefix(':') {
            rest.split([';', '"', '\'']).next()
        } else {
            None
        };
        if let Some(v) = value {
            let v = v
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            values.push(v.trim_start().to_string());
        }
    }
    values
}

/// Images the document refers to: inline base64 (`data:`) and local files (a path or
/// `file://`). Remote URLs are not loaded on the render thread; they draw nothing.
struct Resources {
    font_mgr: FontMgr,
}

impl ResourceProvider for Resources {
    fn load(&self, resource_path: &str, resource_name: &str) -> Option<Data> {
        match resources::helpers::identify_resource_kind(resource_path, resource_name) {
            resources::helpers::ResourceKind::Base64(data) => Some(data),
            resources::helpers::ResourceKind::DownloadFromUrl(url) => {
                let path = crate::pack::uri_path(&url);
                if !path.starts_with('/') && !cfg!(windows) {
                    eprintln!("[lintel] svg: no loader for {url}");
                    return None;
                }
                std::fs::read(&*path)
                    .ok()
                    .map(|bytes| Data::new_copy(&bytes))
            }
        }
    }

    fn load_typeface(&self, name: &str, url: &str) -> Option<skia_safe::Typeface> {
        resources::helpers::load_typeface(self, &self.font_mgr, name, url)
    }

    fn font_mgr(&self) -> FontMgr {
        self.font_mgr.clone()
    }
}

struct Entry {
    dom: Dom,
    /// The last recording and the size it was made for.
    picture: RefCell<Option<(Picture, (f32, f32))>>,
}

pub struct Svgs {
    entries: HashMap<Tag, Entry>,
    /// Made once: a system manager costs about 15 ms to make with fontconfig.
    fonts: SvgFonts,
}

impl Svgs {
    pub fn new() -> Svgs {
        Svgs {
            entries: HashMap::new(),
            fonts: SvgFonts::new(),
        }
    }

    /// New document text for `tag`. A document that does not parse draws nothing.
    pub fn set(&mut self, tag: Tag, xml: &str, fonts: &Fonts) {
        let provider: NativeResourceProvider = Resources {
            font_mgr: self.fonts.for_document(xml, fonts),
        }
        .into();
        match Dom::from_str(xml, provider) {
            Ok(dom) => {
                self.entries.insert(
                    tag,
                    Entry {
                        dom,
                        picture: RefCell::new(None),
                    },
                );
            }
            Err(e) => {
                eprintln!("[lintel] svg {tag}: {e:?}");
                self.entries.remove(&tag);
            }
        }
    }

    pub fn remove(&mut self, tag: Tag) {
        self.entries.remove(&tag);
    }

    /// Draw the document of `tag` into `rect` (the node's box), clipped to it as the outer
    /// `<svg>` is on the web.
    pub fn paint(&self, tag: Tag, canvas: &Canvas, rect: Rect) {
        let Some(entry) = self.entries.get(&tag) else {
            return;
        };
        let size = (rect.width(), rect.height());
        if size.0 <= 0.0 || size.1 <= 0.0 {
            return;
        }
        let mut cached = entry.picture.borrow_mut();
        if cached.as_ref().is_none_or(|(_, s)| *s != size) {
            let mut recorder = PictureRecorder::new();
            let rec = recorder.begin_recording(Rect::from_wh(size.0, size.1), false);
            // set_container_size needs `&mut`; the Dom is only used here, on the render thread.
            let mut dom = entry.dom.clone();
            dom.set_container_size(size);
            dom.render(rec);
            *cached = recorder
                .finish_recording_as_picture(None)
                .map(|p| (p, size));
        }
        if let Some((picture, _)) = cached.as_ref() {
            canvas.save();
            canvas.clip_rect(rect, ClipOp::Intersect, true);
            canvas.translate((rect.left, rect.top));
            canvas.draw_picture(picture, None, None);
            canvas.restore();
        }
    }
}
