use crate::GlyphId;
use crate::glyph_name::{glyph_name_to_unicode, normalized_glyph_name};
use crate::outline::{FontInfo, OutlineSource};
use crate::program::FontProgram;
use crate::query::FontFlags;
use crate::simple::{CodeCache, SimpleEncoding, Widths, non_nul_to_unicode};
use crate::standard_font::{StandardFont, StandardKind, select_standard_font};
use crate::{FontLoader, ProgramLoader, read_to_unicode, strip_subset_prefix};
use hayro_cmap::{BfString, CMap};
use hayro_syntax::object::dict::keys::{BASE_FONT, FONT_DESC, FONT_FILE, FONT_FILE3, FONT_WEIGHT};
use hayro_syntax::object::{Dict, Name, Stream};

#[derive(Debug)]
pub(crate) struct Type1Font {
    kind: Kind,
    to_unicode: Option<CMap>,
}

impl Type1Font {
    pub(crate) fn new(dict: &Dict<'_>, loader: &FontLoader<'_>) -> Option<Self> {
        let to_unicode = read_to_unicode(dict, loader.cmap_resolver);
        let kind = match EmbeddedKind::new(dict, loader) {
            Some(embedded) => Kind::Embedded(embedded),
            None if has_font_file(dict) => {
                Kind::Standard(StandardKind::substitute(dict, &loader.programs)?)
            }
            None => Kind::Standard(
                StandardKind::new(dict, &loader.programs)
                    .or_else(|| StandardKind::substitute(dict, &loader.programs))?,
            ),
        };

        Some(Self { kind, to_unicode })
    }

    pub(crate) fn new_standard(font: StandardFont, loader: &ProgramLoader<'_>) -> Option<Self> {
        let dict = Dict::default();
        let standard = StandardKind::new_with_standard(&dict, font, true, loader)?;

        Some(Self {
            kind: Kind::Standard(standard),
            to_unicode: None,
        })
    }

    pub(crate) fn map_code(&self, code: u8) -> GlyphId {
        match &self.kind {
            Kind::Standard(s) => s.map_code(code),
            Kind::Embedded(e) => e.map_code(code),
        }
    }

    pub(crate) fn source(&self) -> OutlineSource {
        match &self.kind {
            Kind::Standard(s) => s.source(),
            Kind::Embedded(e) => OutlineSource::Program(e.program.clone()),
        }
    }

    pub(crate) fn is_standard(&self) -> bool {
        matches!(self.kind, Kind::Standard(_))
    }

    pub(crate) fn glyph_stretch(&self, glyph: GlyphId, code: u8) -> f64 {
        match &self.kind {
            Kind::Standard(s) => s.glyph_stretch(glyph, code),
            Kind::Embedded(_) => 1.0,
        }
    }

    pub(crate) fn glyph_width(&self, code: u8) -> Option<f32> {
        match &self.kind {
            Kind::Standard(s) => s.glyph_width(code),
            Kind::Embedded(e) => e.glyph_width(code),
        }
    }

    pub(crate) fn font_info(&self) -> FontInfo {
        match &self.kind {
            Kind::Standard(s) => s.font_info(),
            Kind::Embedded(e) => e.font_info(),
        }
    }

    pub(crate) fn char_code_to_unicode(&self, char_code: u32) -> Option<BfString> {
        non_nul_to_unicode(self.to_unicode.as_ref(), char_code).or_else(|| {
            let code = char_code as u8;
            match &self.kind {
                Kind::Standard(s) => s.char_code_to_unicode(code),
                Kind::Embedded(e) => e.char_code_to_unicode(code),
            }
        })
    }
}

#[derive(Debug)]
enum Kind {
    Standard(StandardKind),
    Embedded(EmbeddedKind),
}

#[derive(Debug)]
struct EmbeddedKind {
    program: FontProgram,
    encoding: SimpleEncoding,
    widths: Widths,
    standard_font: Option<StandardFont>,
    code_to_glyph: CodeCache<GlyphId>,
    postscript_name: Option<String>,
    font_flags: FontFlags,
    font_weight: Option<u32>,
}

impl EmbeddedKind {
    fn new(dict: &Dict<'_>, loader: &FontLoader<'_>) -> Option<Self> {
        let descriptor = dict.get::<Dict<'_>>(FONT_DESC)?;
        let data = descriptor
            .get::<Stream<'_>>(FONT_FILE3)
            .or_else(|| descriptor.get::<Stream<'_>>(FONT_FILE))?;
        let program = loader.programs.load(&data)?;

        let encoding = SimpleEncoding::new(dict);
        let widths = Widths::new(dict, &descriptor)?;
        let standard_font = select_standard_font(dict, &descriptor).map(|(f, _)| f);
        let postscript_name = dict
            .get::<Name<'_>>(BASE_FONT)
            .map(|n| strip_subset_prefix(n.as_str()).to_string());
        let font_flags = FontFlags::from_descriptor(&descriptor);
        let font_weight = descriptor.get::<u32>(FONT_WEIGHT);

        Some(Self {
            program,
            encoding,
            widths,
            standard_font,
            code_to_glyph: CodeCache::new(),
            postscript_name,
            font_flags,
            font_weight,
        })
    }

    fn font_info(&self) -> FontInfo {
        let flags = self.font_flags;

        FontInfo {
            postscript_name: self.postscript_name.clone(),
            weight: self
                .program
                .weight()
                .or(self.font_weight)
                .or_else(|| flags.contains(FontFlags::FORCE_BOLD).then_some(700)),
            is_italic: flags.contains(FontFlags::ITALIC) || self.program.is_italic(),
            is_serif: flags.contains(FontFlags::SERIF),
            is_monospace: flags.contains(FontFlags::FIXED_PITCH) || self.program.is_monospace(),
            ..FontInfo::default()
        }
    }

    fn glyph_by_name(&self, name: &str) -> Option<GlyphId> {
        self.program
            .glyph_by_name(name)
            .or_else(|| self.program.glyph_by_name(normalized_glyph_name(name)))
    }

    fn map_code(&self, code: u8) -> GlyphId {
        self.code_to_glyph.get(code, || self.lookup_glyph(code))
    }

    fn lookup_glyph(&self, code: u8) -> GlyphId {
        match self.encoding.glyph_name(code, || None) {
            Some(name) => self.glyph_by_name(name),
            // Deliberately uses the CFF encoding of OpenType programs instead of their `cmap`.
            None if self.encoding.is_builtin() => self.program.builtin_encoding_glyph(code),
            None => None,
        }
        .unwrap_or(GlyphId::NOTDEF)
    }

    fn code_to_ps_name(&self, code: u8) -> Option<&str> {
        self.encoding
            .glyph_name(code, || self.program.builtin_encoding_glyph_name(code))
    }

    fn glyph_width(&self, code: u8) -> Option<f32> {
        self.widths.get(code).or_else(|| {
            let sf = self.standard_font?;
            self.code_to_ps_name(code).and_then(|name| sf.width(name))
        })
    }

    fn char_code_to_unicode(&self, code: u8) -> Option<BfString> {
        let is_zapf_dingbats = matches!(self.standard_font, Some(StandardFont::ZapfDingBats));
        self.code_to_ps_name(code)
            .and_then(|name| glyph_name_to_unicode(name, is_zapf_dingbats))
    }
}

fn has_font_file(dict: &Dict<'_>) -> bool {
    dict.get::<Dict<'_>>(FONT_DESC)
        .is_some_and(|dict| dict.contains_key(FONT_FILE) || dict.contains_key(FONT_FILE3))
}
