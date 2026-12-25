//! M2: the format file that \dump writes.
//!
//! TeX's format is a memory image of mem[] and eqtb (tex.web:23767).  Prelum has
//! neither array, so it writes its own state instead: the interner, the macro
//! arena, the meanings, the registers, the font table (a TFM image per font),
//! the box registers, the hyphenation tries and the catcode table.  The result
//! is a **cache, not a contract** (docs/07-spec.md 4.5): a release may
//! invalidate it, and it is never readable by TeX or by pdftex.
//!
//! The header names the engine that wrote the file and the payload carries a
//! checksum, so a stale or damaged cache is refused rather than half applied.
//! The interpreter does not write the file: \dump ends the run with
//! [Stop::Dumped] and the host decides where the bytes go, which is what keeps
//! the engine free of a filesystem and usable from wasm.
//!
//! The behaviour is specified in spec/format.allium.

mod bytes;
mod codec;

use prelum_box::Node;
use prelum_expand::eqtb::{
    DimenPar, GluePar, IntPar, MarkClassState, MathSize, Primitive, ToksPar, MATH_FAMILIES,
    REGISTERS,
};
use prelum_expand::eqtb::Letterspace;
use prelum_expand::{Eqtb, Font, Interaction, Interpreter, Macro};
use prelum_expand::FontMetrics;
use prelum_font_tfm::Tfm;
use prelum_hyphen::LANGUAGES;
use prelum_input::{name_code, Catcode, CatcodeTable, Cs, Interner, NameKind, Personality};

use bytes::{fnv1a, Reader, Writer};

/// The first bytes of a format file.
pub const MAGIC: &[u8] = b"PRELUMFMT";

/// The layout version.  A change to what a section holds bumps this and
/// [ENGINE], because a file from another build is not readable.
pub const VERSION: u32 = 18;

/// The identity of the state this module writes.
///
/// Any change to a section -- a field added, a tag renumbered, a table resized
/// -- MUST change this string.  It is hashed into the header, so a format
/// written by one build is refused by another instead of being misread.
const ENGINE: &str = "prelum 0.0.1 format 17";

/// The hash of [ENGINE] and of the primitive table.
///
/// The primitive table is part of the image: a format stores a `Meaning` per
/// control sequence, and `Meaning::Primitive` holds the variant's position.
/// Inserting a primitive in the middle of the enum renumbers every one after
/// it, so the names and their order go into the hash too.  That way a build
/// that grew a primitive refuses an older format instead of reading a
/// different primitive than the one it wrote.
#[must_use]
pub fn engine_hash() -> u64 {
    let mut bytes = ENGINE.as_bytes().to_vec();
    for primitive in Primitive::ALL {
        bytes.extend_from_slice(primitive.name());
        bytes.push(0);
    }
    fnv1a(&bytes)
}

/// Why a format file was refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FormatError {
    /// The magic is not there: this is not a Prelum format.
    NotAFormat,
    /// The layout version is not this one.
    Version { found: u32 },
    /// The file was written by a different engine build.
    Engine,
    /// The file ends before a field does.
    Truncated,
    /// There are bytes after the payload.
    Trailing,
    /// The payload does not hash to the checksum in the header.
    Checksum { expected: u64, found: u64 },
    /// A section does not end where its length says.
    Section { name: &'static str },
    /// A value tag this version does not write.
    BadTag { what: &'static str, tag: u8 },
    /// A value outside the range of the table it indexes.
    OutOfRange { what: &'static str, value: u32 },
    /// A field that is well formed but not a value this engine can hold.
    Malformed { what: &'static str },
    /// A name did not get the id the file gave it.
    Name { index: u32 },
    /// A font's metric file could not be read back.
    Tfm(prelum_font_tfm::TfmError),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAFormat => write!(f, "not a Prelum format"),
            Self::Version { found } => write!(f, "format version {found}, expected {VERSION}"),
            Self::Engine => write!(f, "the format was written by a different engine"),
            Self::Truncated => write!(f, "the format ends in the middle of a field"),
            Self::Trailing => write!(f, "the format has bytes after its payload"),
            Self::Checksum { expected, found } => {
                write!(f, "checksum {found:#x}, expected {expected:#x}")
            }
            Self::Section { name } => write!(f, "the {name} section has the wrong length"),
            Self::BadTag { what, tag } => write!(f, "{what} has tag {tag}"),
            Self::OutOfRange { what, value } => write!(f, "{what} is out of range: {value}"),
            Self::Malformed { what } => write!(f, "{what} is malformed"),
            Self::Name { index } => write!(f, "name {index} was interned under another id"),
            Self::Tfm(e) => write!(f, "a font has a bad metric file: {e:?}"),
        }
    }
}

impl std::error::Error for FormatError {}

impl From<prelum_font_tfm::TfmError> for FormatError {
    fn from(e: prelum_font_tfm::TfmError) -> Self {
        Self::Tfm(e)
    }
}

// ---------------------------------------------------------------- writing

/// The state of an engine, as a file.
///
/// Deterministic: the same state always produces the same bytes, because every
/// table is written in slot order and nothing is keyed by a hash map.
#[must_use]
pub fn save(engine: &Interpreter) -> Vec<u8> {
    let payload = payload(engine);
    let mut out = Writer::new();
    out.raw(MAGIC);
    out.u32(VERSION);
    out.u64(engine_hash());
    // Which engine wrote the file: a format is a memory image of one
    // personality's eqtb, so it is refused by the other (docs/08 F10).
    out.u8(engine.personality().as_u8());
    out.u32(u32::try_from(payload.len()).expect("a payload is shorter than 4 GiB"));
    out.u64(fnv1a(&payload));
    out.raw(&payload);
    out.finish()
}

fn payload(engine: &Interpreter) -> Vec<u8> {
    let eqtb = engine.expander().eqtb();
    let lexer = engine.expander().lexer();
    let mut out = Writer::new();
    section(&mut out, names(lexer.interner()));
    section(&mut out, macros(eqtb));
    section(&mut out, fonts(eqtb));
    section(&mut out, meanings(eqtb, lexer.interner()));
    section(&mut out, registers(eqtb));
    section(&mut out, scalars(eqtb, engine.expander().partoken()));
    section(&mut out, boxes(eqtb));
    section(&mut out, marks(eqtb));
    section(&mut out, hyphenation(engine));
    section(&mut out, catcodes(lexer));
    out.finish()
}

fn section(out: &mut Writer, body: Writer) {
    let body = body.finish();
    out.u32(u32::try_from(body.len()).expect("a section is shorter than 4 GiB"));
    out.raw(&body);
}

fn names(interner: &Interner) -> Writer {
    let mut w = Writer::new();
    w.u32(u32::try_from(interner.len()).expect("fewer than 4 Gi control sequences"));
    for (_, name, kind) in interner.names() {
        w.u8(match kind {
            NameKind::Single => 0,
            NameKind::Multi => 1,
            NameKind::Active => 2,
        });
        w.blob(name);
    }
    w
}

fn macros(eqtb: &Eqtb) -> Writer {
    let mut w = Writer::new();
    w.u32(u32::try_from(eqtb.macro_count()).expect("fewer than 4 Gi macros"));
    for m in eqtb.macros() {
        let mut flags = 0u8;
        if m.long {
            flags |= 1;
        }
        if m.outer {
            flags |= 2;
        }
        if m.protected {
            flags |= 4;
        }
        w.u8(flags);
        codec::write_plain_tokens(&mut w, &m.param_text);
        codec::write_tokens(&mut w, &m.body);
    }
    w
}

fn fonts(eqtb: &Eqtb) -> Writer {
    let mut w = Writer::new();
    w.u32(u32::try_from(eqtb.font_count()).expect("fewer than 4 Gi fonts"));
    for i in 0..eqtb.font_count() {
        let font = eqtb.font(u16::try_from(i).expect("fewer than 65536 fonts"));
        match font.id {
            Some(cs) => {
                w.u8(1);
                w.u32(cs.index());
            }
            None => w.u8(0),
        }
        w.blob(&font.name);
        w.blob(&font.base_name);
        w.u32(u32::try_from(font.params.len()).expect("a parameter list is short"));
        for p in &font.params {
            w.i32(*p);
        }
        w.i32(font.hyphen_char);
        w.i32(font.skew_char);
        w.i32(font.size);
        // The per-character integers (`\efcode`, `\lpcode`, ...): they live
        // on the font, so a format that set them must restore them
        // (pdftex web, assign_font_int).
        w.u32(u32::try_from(font.char_codes.len()).expect("fewer than 4 Gi codes"));
        for (&(kind, ch), &value) in &font.char_codes {
            w.u8(kind);
            w.u32(ch);
            w.i32(value);
        }
        match &font.metrics {
            Some(FontMetrics::Tfm(tfm)) => {
                w.u8(1);
                w.blob(&tfm.to_bytes());
            }
            // A native font carries its program, not a metric table; the
            // record's size is all the reader needs to rebuild the metrics.
            Some(FontMetrics::OpenType(font)) => {
                w.u8(2);
                w.blob(font.program());
            }
            None => w.u8(0),
        }
        match font.letterspace {
            Some(ls) => {
                w.u8(1);
                w.i32(ls.delta);
                w.i32(ls.shift);
            }
            None => w.u8(0),
        }
    }
    w
}

fn meanings(eqtb: &Eqtb, interner: &Interner) -> Writer {
    let mut w = Writer::new();
    w.u32(u32::try_from(interner.len()).expect("fewer than 4 Gi meanings"));
    for (cs, _, _) in interner.names() {
        codec::write_meaning(&mut w, &eqtb.get(cs));
    }
    w
}

fn registers(eqtb: &Eqtb) -> Writer {
    let mut w = Writer::new();
    for i in 0..REGISTERS {
        w.i32(eqtb.count(u16::try_from(i).expect("a register is in range")));
    }
    for i in 0..REGISTERS {
        w.i32(eqtb.dimen(u16::try_from(i).expect("a register is in range")));
    }
    for p in IntPar::ALL {
        // e-TeX disables every enhancement before it dumps (etex.ch:3232:
        // `for j:=0 to eTeX_states-1 do eTeX_state(j):=0`), so a format never
        // carries `\TeXXeTstate` on.  The test document relies on it: a
        // direction directive after a load must be "Improper \beginL".
        let value = if *p == IntPar::TeXXeTstate {
            0
        } else {
            eqtb.int_par(*p)
        };
        w.i32(value);
    }
    for p in DimenPar::ALL {
        w.i32(eqtb.dimen_par(*p));
    }
    for p in GluePar::ALL {
        codec::write_glue(&mut w, &eqtb.glue_par(*p));
    }
    for p in ToksPar::ALL {
        codec::write_tokens(&mut w, eqtb.toks_par(*p));
    }
    for i in 0..REGISTERS {
        codec::write_tokens(
            &mut w,
            eqtb.toks(u16::try_from(i).expect("a register is in range")),
        );
    }
    for i in 0..REGISTERS {
        codec::write_glue(
            &mut w,
            &eqtb.skip(u16::try_from(i).expect("a register is in range")),
        );
    }
    for i in 0..REGISTERS {
        codec::write_glue(
            &mut w,
            &eqtb.mu_skip(u16::try_from(i).expect("a register is in range")),
        );
    }
    codec::write_codes(&mut w, eqtb);
    w
}

fn scalars(eqtb: &Eqtb, partoken: prelum_input::Cs) -> Writer {
    let mut w = Writer::new();
    for size in MathSize::ALL {
        for family in 0..MATH_FAMILIES {
            w.u16(eqtb.math_font(size, u8::try_from(family).expect("256 families")));
        }
    }
    w.u16(eqtb.cur_font());
    w.u8(match eqtb.interaction() {
        Interaction::Batch => 0,
        Interaction::Nonstop => 1,
        Interaction::Scroll => 2,
        Interaction::ErrorStop => 3,
    });
    w.u32(partoken.index());
    w
}

fn boxes(eqtb: &Eqtb) -> Writer {
    let mut w = Writer::new();
    for i in 0..REGISTERS {
        match eqtb.box_register(u16::try_from(i).expect("a register is in range")) {
            Some(node) => {
                w.u8(1);
                codec::write_node(&mut w, node);
            }
            None => w.u8(0),
        }
    }
    w
}

/// The sparse current marks of the non-zero mark classes (etex.ch:5807).
/// Class 0 is in the token parameters saved by [`registers`].
fn marks(eqtb: &Eqtb) -> Writer {
    let mut w = Writer::new();
    let states: Vec<(u16, &MarkClassState)> = eqtb
        .mark_class_states()
        .filter(|(class, _)| *class != 0)
        .collect();
    w.u32(u32::try_from(states.len()).expect("fewer than 4 Gi mark classes"));
    for (class, state) in states {
        w.u16(class);
        for value in [
            &state.top,
            &state.first,
            &state.bot,
            &state.split_first,
            &state.split_bot,
        ] {
            match value {
                Some(tokens) => {
                    w.u8(1);
                    codec::write_tokens(&mut w, tokens);
                }
                None => w.u8(0),
            }
        }
    }
    w
}

fn hyphenation(engine: &Interpreter) -> Writer {
    let mut w = Writer::new();
    let tables = engine.hyphenation();
    for lang in 0..LANGUAGES {
        let lang = u8::try_from(lang).expect("fewer than 256 languages");
        let patterns = tables.patterns(lang);
        w.u32(u32::try_from(patterns.len()).expect("a pattern list is short"));
        for (letters, values) in &patterns {
            w.blob(letters);
            w.blob(values);
        }
        let exceptions = tables.exceptions(lang);
        w.u32(u32::try_from(exceptions.len()).expect("an exception list is short"));
        for (word, positions) in exceptions {
            w.blob(word);
            w.blob(positions);
        }
        // e-TeX's saved hyphenation codes travel with the language's
        // patterns (etex.ch:6230).
        match tables.hyph_codes(lang) {
            Some(codes) => {
                w.u8(1);
                for code in codes {
                    w.u8(*code);
                }
            }
            None => w.u8(0),
        }
    }
    w
}

fn catcodes(lexer: &prelum_input::Lexer) -> Writer {
    let mut w = Writer::new();
    for ch in 0..=255u8 {
        w.u8(lexer.catcodes().get(u32::from(ch)).as_u8());
    }
    // The sparse part above 255 (docs/08 F7).  It is part of the state: a
    // format that used `\catcode` on a scalar has to come back with it.
    let above: Vec<(u32, u8)> = lexer
        .catcodes()
        .above()
        .map(|(code, cat)| (code, cat.as_u8()))
        .collect();
    w.u32(u32::try_from(above.len()).expect("fewer than 4 Gi entries"));
    for (code, cat) in above {
        w.u32(code);
        w.u8(cat);
    }
    match lexer.endlinechar() {
        Some(ch) => {
            w.u8(1);
            w.u8(ch);
        }
        None => w.u8(0),
    }
    w
}

// ---------------------------------------------------------------- reading

/// Load a format into a fresh engine.
///
/// The catcode table is read first, because it is what an interpreter is built
/// from; everything else is replayed in the order the writer wrote it, so every
/// dense id -- a control sequence, a macro, a font -- is the id it was.
pub fn load(bytes: &[u8]) -> Result<Interpreter, FormatError> {
    let mut r = Reader::new(bytes);
    if r.bytes(MAGIC.len())? != MAGIC {
        return Err(FormatError::NotAFormat);
    }
    let version = r.u32()?;
    if version != VERSION {
        return Err(FormatError::Version { found: version });
    }
    if r.u64()? != engine_hash() {
        return Err(FormatError::Engine);
    }
    let personality =
        Personality::from_u8(r.u8()?).ok_or(FormatError::Malformed {
            what: "a personality",
        })?;
    let len = r.u32()? as usize;
    let expected = r.u64()?;
    let payload = r.bytes(len)?;
    if r.remaining() != 0 {
        return Err(FormatError::Trailing);
    }
    let found = fnv1a(payload);
    if found != expected {
        return Err(FormatError::Checksum { expected, found });
    }

    let mut s = Reader::new(payload);
    let mut s_names = s.section()?;
    let mut s_macros = s.section()?;
    let mut s_fonts = s.section()?;
    let mut s_meanings = s.section()?;
    let mut s_registers = s.section()?;
    let mut s_scalars = s.section()?;
    let mut s_boxes = s.section()?;
    let mut s_marks = s.section()?;
    let mut s_hyphen = s.section()?;
    let mut s_catcodes = s.section()?;
    s.finish("payload")?;

    let (catcodes, endline) = read_catcodes(&mut s_catcodes)?;
    s_catcodes.finish("catcodes")?;
    let mut engine = Interpreter::with_personality(personality, catcodes);
    engine.expander_mut().lexer_mut().set_endlinechar(endline);

    read_names(
        &mut s_names,
        engine.expander_mut().lexer_mut().interner_mut(),
    )?;
    s_names.finish("names")?;

    let list = {
        let (_, lexer) = engine.expander_mut().parts_mut();
        read_macros(&mut s_macros, lexer.interner())?
    };
    s_macros.finish("macros")?;
    let macro_ids = {
        let (eqtb, _) = engine.expander_mut().parts_mut();
        list.into_iter()
            .map(|m| eqtb.add_macro(m))
            .collect::<Vec<_>>()
    };

    {
        let (eqtb, lexer) = engine.expander_mut().parts_mut();
        read_fonts(&mut s_fonts, eqtb, lexer.interner())?;
    }
    s_fonts.finish("fonts")?;

    {
        let (eqtb, lexer) = engine.expander_mut().parts_mut();
        let slots: Vec<Cs> = lexer.interner().names().map(|(cs, _, _)| cs).collect();
        let n = s_meanings.u32()? as usize;
        if n != slots.len() {
            return Err(FormatError::Section { name: "meanings" });
        }
        for cs in slots {
            let meaning = codec::read_meaning(&mut s_meanings, &macro_ids)?;
            eqtb.set(cs, meaning, true);
        }
        // Every meaning that names a macro now holds its own reference, so the
        // handles `add_macro` handed out are dropped; a macro no meaning names
        // was already dead and goes back to the free list.
        for id in &macro_ids {
            eqtb.release_macro(*id);
        }
    }
    s_meanings.finish("meanings")?;

    {
        let (eqtb, lexer) = engine.expander_mut().parts_mut();
        read_registers(&mut s_registers, eqtb, lexer.interner())?;
    }
    s_registers.finish("registers")?;

    let partoken = {
        let (eqtb, lexer) = engine.expander_mut().parts_mut();
        read_scalars(&mut s_scalars, eqtb, lexer.interner())?
    };
    s_scalars.finish("scalars")?;
    engine.expander_mut().set_partoken(partoken);

    {
        let (eqtb, lexer) = engine.expander_mut().parts_mut();
        read_boxes(&mut s_boxes, eqtb, lexer.interner())?;
    }
    s_boxes.finish("boxes")?;

    {
        let (eqtb, lexer) = engine.expander_mut().parts_mut();
        read_marks(&mut s_marks, eqtb, lexer.interner())?;
    }
    s_marks.finish("marks")?;

    read_hyphenation(&mut s_hyphen, engine.hyphenation_mut())?;
    s_hyphen.finish("hyphenation")?;
    engine.mark_format_loaded();

    Ok(engine)
}

fn read_names(r: &mut Reader<'_>, interner: &mut Interner) -> Result<(), FormatError> {
    let n = r.u32()? as usize;
    if n > r.remaining() {
        return Err(FormatError::Truncated);
    }
    for i in 0..n {
        let kind = match r.u8()? {
            0 => NameKind::Single,
            1 => NameKind::Multi,
            2 => NameKind::Active,
            tag => {
                return Err(FormatError::BadTag {
                    what: "a name",
                    tag,
                })
            }
        };
        let name = r.blob()?;
        // A single-character name is its byte below 256 and its UTF-8
        // form above it, so the kind is what decides the namespace, not the
        // length of the blob.
        let cs = match (kind, name_code(name)) {
            (NameKind::Single, Some(code)) => interner.intern_single(code),
            (NameKind::Active, Some(code)) => interner.intern_active(code),
            (NameKind::Multi, _) => interner.intern_multi(name),
            _ => {
                return Err(FormatError::Malformed {
                    what: "a control symbol",
                })
            }
        };
        if cs.index() != u32::try_from(i).expect("fewer than 4 Gi names") {
            return Err(FormatError::Name {
                index: u32::try_from(i).expect("fewer than 4 Gi names"),
            });
        }
    }
    Ok(())
}

fn read_macros(r: &mut Reader<'_>, interner: &Interner) -> Result<Vec<Macro>, FormatError> {
    let n = r.u32()? as usize;
    if n > r.remaining() {
        return Err(FormatError::Truncated);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let flags = r.u8()?;
        let param_text: std::rc::Rc<[prelum_input::Token]> = codec::read_tokens(r, interner)?
            .into_iter()
            .map(|(token, _)| token)
            .collect::<Vec<_>>()
            .into();
        let body: std::rc::Rc<[prelum_input::Spanned]> =
            codec::read_tokens(r, interner)?.into();
        out.push(Macro {
            param_text,
            body,
            long: flags & 1 != 0,
            outer: flags & 2 != 0,
            protected: flags & 4 != 0,
        });
    }
    Ok(out)
}

fn read_fonts(r: &mut Reader<'_>, eqtb: &mut Eqtb, interner: &Interner) -> Result<(), FormatError> {
    let n = r.u32()? as usize;
    if n > r.remaining() {
        return Err(FormatError::Truncated);
    }
    for i in 0..n {
        let id = match r.u8()? {
            0 => None,
            1 => {
                let index = r.u32()?;
                Some(interner.cs(index).ok_or(FormatError::OutOfRange {
                    what: "a font identifier",
                    value: index,
                })?)
            }
            tag => {
                return Err(FormatError::BadTag {
                    what: "a font",
                    tag,
                })
            }
        };
        let name = r.blob()?.into();
        let base_name = r.blob()?.into();
        let count = r.u32()? as usize;
        if count > r.remaining() {
            return Err(FormatError::Truncated);
        }
        let mut params = Vec::with_capacity(count);
        for _ in 0..count {
            params.push(r.i32()?);
        }
        let hyphen_char = r.i32()?;
        let skew_char = r.i32()?;
        let size = r.i32()?;
        let code_count = r.u32()? as usize;
        if code_count > r.remaining() {
            return Err(FormatError::Truncated);
        }
        let mut char_codes = std::collections::BTreeMap::new();
        for _ in 0..code_count {
            let kind = r.u8()?;
            let ch = r.u32()?;
            let value = r.i32()?;
            char_codes.insert((kind, ch), value);
        }
        let metrics = match r.u8()? {
            0 => None,
            1 => {
                let image = r.blob()?;
                Some(FontMetrics::Tfm(Tfm::parse(image)?.at(size)))
            }
            2 => {
                let program = r.blob()?;
                let font = prelum_font_otf::OtfFont::parse(program, size).map_err(|_| {
                    FormatError::Malformed {
                        what: "an OpenType font",
                    }
                })?;
                Some(FontMetrics::OpenType(std::sync::Arc::new(font)))
            }
            tag => {
                return Err(FormatError::BadTag {
                    what: "a font",
                    tag,
                })
            }
        };
        // The metric image stores the base widths; the letterspace amount
        // widens them again, as `\letterspacefont` did before the dump.
        let letterspace = match r.u8()? {
            0 => None,
            1 => Some(Letterspace {
                delta: r.i32()?,
                shift: r.i32()?,
            }),
            tag => {
                return Err(FormatError::BadTag {
                    what: "letterspace",
                    tag,
                })
            }
        };
        let metrics = match (&metrics, letterspace) {
            (Some(FontMetrics::Tfm(tfm)), Some(ls)) => {
                Some(FontMetrics::Tfm(tfm.letterspaced(ls.delta, false)))
            }
            _ => metrics,
        };
        let font = Font {
            id,
            name,
            base_name,
            params,
            hyphen_char,
            skew_char,
            char_codes,
            size,
            metrics,
            letterspace,
        };
        if i == 0 {
            *eqtb.font_mut(0) = font;
        } else if usize::from(eqtb.add_font(font)) != i {
            return Err(FormatError::Name {
                index: u32::try_from(i).expect("fewer than 4 Gi fonts"),
            });
        }
    }
    Ok(())
}

fn read_registers(
    r: &mut Reader<'_>,
    eqtb: &mut Eqtb,
    interner: &Interner,
) -> Result<(), FormatError> {
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("a register is in range");
        let v = r.i32()?;
        eqtb.set_count(i, v, true);
    }
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("a register is in range");
        let v = r.i32()?;
        eqtb.set_dimen(i, v, true);
    }
    for p in IntPar::ALL {
        let v = r.i32()?;
        eqtb.set_int_par(*p, v, true);
    }
    for p in DimenPar::ALL {
        let v = r.i32()?;
        eqtb.set_dimen_par(*p, v, true);
    }
    for p in GluePar::ALL {
        let v = codec::read_glue(r)?;
        eqtb.set_glue_par(*p, v, true);
    }
    for p in ToksPar::ALL {
        let v = codec::read_tokens(r, interner)?;
        eqtb.set_toks_par(*p, v, true);
    }
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("a register is in range");
        let v = codec::read_tokens(r, interner)?;
        eqtb.set_toks(i, v, true);
    }
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("a register is in range");
        let v = codec::read_glue(r)?;
        eqtb.set_skip(i, v, true);
    }
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("a register is in range");
        let v = codec::read_glue(r)?;
        eqtb.set_mu_skip(i, v, true);
    }
    codec::read_codes(r, eqtb, interner)
}

fn read_scalars(
    r: &mut Reader<'_>,
    eqtb: &mut Eqtb,
    interner: &prelum_input::Interner,
) -> Result<prelum_input::Cs, FormatError> {
    for size in MathSize::ALL {
        for family in 0..MATH_FAMILIES {
            let font = r.u16()?;
            eqtb.set_math_font(size, u8::try_from(family).expect("256 families"), font, true);
        }
    }
    let cur = r.u16()?;
    eqtb.set_cur_font(cur);
    let interaction = match r.u8()? {
        0 => Interaction::Batch,
        1 => Interaction::Nonstop,
        2 => Interaction::Scroll,
        3 => Interaction::ErrorStop,
        tag => {
            return Err(FormatError::BadTag {
                what: "an interaction mode",
                tag,
            })
        }
    };
    eqtb.set_interaction(interaction);
    let partoken = r.u32()?;
    let cs = interner.cs(partoken).ok_or(FormatError::OutOfRange {
        what: "the paragraph token",
        value: partoken,
    })?;
    Ok(cs)
}

fn read_boxes(
    r: &mut Reader<'_>,
    eqtb: &mut Eqtb,
    interner: &prelum_input::Interner,
) -> Result<(), FormatError> {
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("a register is in range");
        let node: Option<Node> = match r.u8()? {
            0 => None,
            1 => Some(codec::read_node(r, interner)?),
            tag => {
                return Err(FormatError::BadTag {
                    what: "a box register",
                    tag,
                })
            }
        };
        eqtb.set_box_register(i, node, true);
    }
    Ok(())
}

fn read_marks(
    r: &mut Reader<'_>,
    eqtb: &mut Eqtb,
    interner: &Interner,
) -> Result<(), FormatError> {
    let n = r.u32()? as usize;
    if n > r.remaining() {
        return Err(FormatError::Truncated);
    }
    for _ in 0..n {
        let class = r.u16()?;
        if class == 0 || usize::from(class) >= REGISTERS {
            return Err(FormatError::OutOfRange {
                what: "a mark class",
                value: u32::from(class),
            });
        }
        let mut values = [None, None, None, None, None];
        for value in &mut values {
            *value = match r.u8()? {
                0 => None,
                1 => Some(codec::read_tokens(r, interner)?),
                tag => {
                    return Err(FormatError::BadTag {
                        what: "a mark value",
                        tag,
                    })
                }
            };
        }
        let [top, first, bot, split_first, split_bot] = values;
        eqtb.set_mark_class_state(
            class,
            MarkClassState {
                top,
                first,
                bot,
                split_first,
                split_bot,
            },
        );
    }
    Ok(())
}

fn read_hyphenation(
    r: &mut Reader<'_>,
    tables: &mut prelum_hyphen::Hyphenation,
) -> Result<(), FormatError> {
    for lang in 0..LANGUAGES {
        let lang = u8::try_from(lang).expect("fewer than 256 languages");
        let n = r.u32()? as usize;
        if n > r.remaining() {
            return Err(FormatError::Truncated);
        }
        for _ in 0..n {
            let letters = r.blob()?;
            let values = r.blob()?;
            tables
                .insert_pattern(lang, letters, values)
                .map_err(|_| FormatError::Malformed {
                    what: "a hyphenation pattern",
                })?;
        }
        let n = r.u32()? as usize;
        if n > r.remaining() {
            return Err(FormatError::Truncated);
        }
        for _ in 0..n {
            let word = r.blob()?;
            let positions = r.blob()?;
            tables.insert_exception(lang, word, positions);
        }
        // e-TeX's saved hyphenation codes, when `\savinghyphcodes` kept any.
        match r.u8()? {
            0 => {}
            1 => {
                let mut codes = [0u8; 256];
                for code in &mut codes {
                    *code = r.u8()?;
                }
                tables.set_hyph_codes(lang, codes);
            }
            tag => {
                return Err(FormatError::BadTag {
                    what: "hyphenation codes",
                    tag,
                })
            }
        }
    }
    Ok(())
}

fn read_catcodes(r: &mut Reader<'_>) -> Result<(CatcodeTable, Option<u8>), FormatError> {
    let mut table = CatcodeTable::plain();
    for ch in 0..=255u8 {
        let cat = Catcode::from_u8(r.u8()?).ok_or(FormatError::Malformed { what: "a catcode" })?;
        table.set(u32::from(ch), cat);
    }
    let n = r.u32()? as usize;
    if n > r.remaining() {
        return Err(FormatError::Truncated);
    }
    for _ in 0..n {
        let code = r.u32()?;
        let cat = Catcode::from_u8(r.u8()?).ok_or(FormatError::Malformed { what: "a catcode" })?;
        if code > 255 {
            table.set(code, cat);
        }
    }
    let endline = match r.u8()? {
        0 => None,
        1 => Some(r.u8()?),
        tag => {
            return Err(FormatError::BadTag {
                what: "an endline character",
                tag,
            })
        }
    };
    Ok((table, endline))
}
