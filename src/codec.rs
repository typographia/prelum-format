//! The value encodings: a token, a meaning, a glue, a node.
//!
//! Each is a one-byte tag and a fixed body, so a reader that meets a tag it does
//! not know says so instead of shifting every following field by a byte.

use prelum_box::{
    Discretionary, Glue as BoxGlue, HList, Node, Order, Ratio, Sign, VList, NAMED_GLUE,
};
use prelum_expand::eqtb::{
    Code, DimenPar, Glue as EqtbGlue, GluePar, IntPar, MacroId, Meaning, Primitive, ToksPar,
};
use prelum_input::{Catcode, Interner, SourceSpan, Spanned, Token};

use crate::bytes::{Reader, Writer};
use crate::FormatError;

fn bad(what: &'static str, tag: u8) -> FormatError {
    FormatError::BadTag { what, tag }
}

fn out_of_range(what: &'static str, value: u32) -> FormatError {
    FormatError::OutOfRange { what, value }
}

// ---------------------------------------------------------------- tokens

/// A token list, without its spans.
///
/// A span points into a source the loaded run never opened, so it is not
/// written; the reader gives every token a synthetic span, and a diagnostic
/// points at the use site instead of at a byte offset in a file that is gone.
pub(crate) fn write_tokens(w: &mut Writer, list: &[Spanned]) {
    w.u32(u32::try_from(list.len()).expect("a list is shorter than 4 Gi elements"));
    for (token, _) in list {
        write_token(w, *token);
    }
}

/// A list of tokens with no spans, which is how a macro body's parameter text
/// is held.
pub(crate) fn write_plain_tokens(w: &mut Writer, list: &[Token]) {
    w.u32(u32::try_from(list.len()).expect("a list is shorter than 4 Gi elements"));
    for token in list {
        write_token(w, *token);
    }
}

fn write_token(w: &mut Writer, token: Token) {
    match token {
        Token::Char(ch, cat) => {
            w.u8(0);
            w.u32(ch as u32);
            w.u8(cat.as_u8());
        }
        Token::Cs(cs) => {
            w.u8(1);
            w.u32(cs.index());
        }
        Token::Param(n) => {
            w.u8(2);
            w.u8(n);
        }
        // The \noexpand marker is consumed by the read that follows it, so
        // it never reaches a body; the tag exists so the token has a code.
        Token::DontExpand => w.u8(3),
    }
}

pub(crate) fn read_tokens(
    r: &mut Reader<'_>,
    interner: &Interner,
) -> Result<Vec<Spanned>, FormatError> {
    let n = r.u32()? as usize;
    // Every token is at least two bytes, so a count larger than the rest of
    // the section is a lie, and is caught before it costs an allocation.
    if n > r.remaining() {
        return Err(FormatError::Truncated);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let token = match r.u8()? {
            0 => {
                let ch = char::from_u32(r.u32()?)
                    .ok_or_else(|| out_of_range("a character", 0))?;
                let cat = Catcode::from_u8(r.u8()?).ok_or_else(|| out_of_range("a catcode", 0))?;
                Token::Char(ch, cat)
            }
            1 => {
                let index = r.u32()?;
                let cs = interner
                    .cs(index)
                    .ok_or_else(|| out_of_range("a control sequence", index))?;
                Token::Cs(cs)
            }
            2 => Token::Param(r.u8()?),
            3 => Token::DontExpand,
            tag => return Err(bad("a token", tag)),
        };
        out.push((token, SourceSpan::SYNTHETIC));
    }
    Ok(out)
}

// ---------------------------------------------------------------- meanings

pub(crate) fn write_meaning(w: &mut Writer, m: &Meaning) {
    match *m {
        Meaning::Undefined => w.u8(0),
        Meaning::Relax => w.u8(1),
        Meaning::Primitive(p) => {
            w.u8(2);
            w.u16(u16::try_from(p.index()).expect("fewer than 65536 primitives"));
        }
        Meaning::Macro(id) => {
            w.u8(3);
            w.u32(id.index());
        }
        Meaning::Count(i) => {
            w.u8(4);
            w.u16(i);
        }
        Meaning::Dimen(i) => {
            w.u8(5);
            w.u16(i);
        }
        Meaning::Font(i) => {
            w.u8(6);
            w.u16(i);
        }
        Meaning::Char(c) => {
            w.u8(7);
            w.u32(c as u32);
        }
        Meaning::CharToken { ch, cat } => {
            w.u8(8);
            w.u32(ch as u32);
            w.u8(cat.as_u8());
        }
        Meaning::MathChar(v) => {
            w.u8(9);
            w.u32(v);
        }
        Meaning::Toks(i) => {
            w.u8(10);
            w.u16(i);
        }
        Meaning::Skip(i) => {
            w.u8(11);
            w.u16(i);
        }
        Meaning::MuSkip(i) => {
            w.u8(12);
            w.u16(i);
        }
        Meaning::IntPar(p) => {
            w.u8(13);
            w.u8(u8::try_from(p.index()).expect("fewer than 256 integer parameters"));
        }
        Meaning::DimenPar(p) => {
            w.u8(14);
            w.u8(u8::try_from(p.index()).expect("fewer than 256 dimension parameters"));
        }
        Meaning::GluePar(p) => {
            w.u8(15);
            w.u8(u8::try_from(p.index()).expect("fewer than 256 glue parameters"));
        }
        Meaning::ToksPar(p) => {
            w.u8(16);
            w.u8(u8::try_from(p.index()).expect("fewer than 256 token parameters"));
        }
        Meaning::UMathChar(v) => {
            w.u8(17);
            w.u32(v);
        }
    }
}

fn slot<T: Copy>(all: &'static [T], tag: u8, what: &'static str) -> Result<T, FormatError> {
    all.get(usize::from(tag))
        .copied()
        .ok_or_else(|| out_of_range(what, u32::from(tag)))
}

/// A meaning, with the macro arena already replayed.
///
/// A macro is named by its slot in the arena.  The arena is written and read in
/// order, so slot n of the file is slot n of the loaded engine.
pub(crate) fn read_meaning(r: &mut Reader<'_>, macros: &[MacroId]) -> Result<Meaning, FormatError> {
    Ok(match r.u8()? {
        0 => Meaning::Undefined,
        1 => Meaning::Relax,
        2 => {
            let i = r.u16()?;
            Meaning::Primitive(
                Primitive::ALL
                    .get(usize::from(i))
                    .copied()
                    .ok_or_else(|| out_of_range("a primitive", u32::from(i)))?,
            )
        }
        3 => {
            let index = r.u32()? as usize;
            Meaning::Macro(
                *macros
                    .get(index)
                    .ok_or_else(|| out_of_range("a macro", index as u32))?,
            )
        }
        4 => Meaning::Count(r.u16()?),
        5 => Meaning::Dimen(r.u16()?),
        6 => Meaning::Font(r.u16()?),
        7 => Meaning::Char(
            char::from_u32(r.u32()?)
                .ok_or_else(|| out_of_range("a character", 0))?,
        ),
        8 => {
            let ch = char::from_u32(r.u32()?)
                .ok_or_else(|| out_of_range("a character", 0))?;
            let cat = Catcode::from_u8(r.u8()?).ok_or_else(|| out_of_range("a catcode", 0))?;
            Meaning::CharToken { ch, cat }
        }
        9 => Meaning::MathChar(r.u32()?),
        10 => Meaning::Toks(r.u16()?),
        11 => Meaning::Skip(r.u16()?),
        12 => Meaning::MuSkip(r.u16()?),
        13 => Meaning::IntPar(slot(IntPar::ALL, r.u8()?, "an integer parameter")?),
        14 => Meaning::DimenPar(slot(DimenPar::ALL, r.u8()?, "a dimension parameter")?),
        15 => Meaning::GluePar(slot(GluePar::ALL, r.u8()?, "a glue parameter")?),
        16 => Meaning::ToksPar(slot(ToksPar::ALL, r.u8()?, "a token parameter")?),
        17 => Meaning::UMathChar(r.u32()?),
        tag => return Err(bad("a meaning", tag)),
    })
}

// ---------------------------------------------------------------- glue

pub(crate) fn write_glue(w: &mut Writer, g: &EqtbGlue) {
    w.i32(g.width);
    w.i32(g.stretch);
    w.u8(g.stretch_order);
    w.i32(g.shrink);
    w.u8(g.shrink_order);
}

pub(crate) fn read_glue(r: &mut Reader<'_>) -> Result<EqtbGlue, FormatError> {
    let width = r.i32()?;
    let stretch = r.i32()?;
    let stretch_order = r.u8()?;
    let shrink = r.i32()?;
    let shrink_order = r.u8()?;
    Ok(EqtbGlue {
        width,
        stretch,
        stretch_order,
        shrink,
        shrink_order,
    })
}

fn write_box_glue(w: &mut Writer, g: &BoxGlue) {
    w.i32(g.width);
    w.i32(g.stretch);
    w.u8(u8::try_from(g.stretch_order.index()).expect("four orders"));
    w.i32(g.shrink);
    w.u8(u8::try_from(g.shrink_order.index()).expect("four orders"));
    match g.name.and_then(|n| NAMED_GLUE.iter().position(|m| *m == n)) {
        Some(i) => w.u8(u8::try_from(i + 1).expect("fewer than 255 names")),
        None => w.u8(0),
    }
}

fn read_box_glue(r: &mut Reader<'_>) -> Result<BoxGlue, FormatError> {
    let width = r.i32()?;
    let stretch = r.i32()?;
    let stretch_order = order(r.u8()?)?;
    let shrink = r.i32()?;
    let shrink_order = order(r.u8()?)?;
    let name = match r.u8()? {
        0 => None,
        n => {
            let i = usize::from(n - 1);
            Some(
                *NAMED_GLUE
                    .get(i)
                    .ok_or_else(|| out_of_range("a glue name", i as u32))?,
            )
        }
    };
    Ok(BoxGlue {
        width,
        stretch,
        shrink,
        stretch_order,
        shrink_order,
        name,
    })
}

fn order(i: u8) -> Result<Order, FormatError> {
    Order::ALL
        .get(usize::from(i))
        .copied()
        .ok_or_else(|| out_of_range("a glue order", u32::from(i)))
}

fn write_setting(w: &mut Writer, s: &prelum_box::GlueSetting) {
    w.u8(u8::try_from(s.sign.index()).expect("three signs"));
    w.u8(u8::try_from(s.order.index()).expect("four orders"));
    w.i64(s.ratio.num());
    w.i64(s.ratio.den());
}

fn read_setting(r: &mut Reader<'_>) -> Result<prelum_box::GlueSetting, FormatError> {
    let sign = match r.u8()? {
        0 => Sign::Normal,
        1 => Sign::Stretching,
        2 => Sign::Shrinking,
        tag => return Err(bad("a glue sign", tag)),
    };
    let order = order(r.u8()?)?;
    let num = r.i64()?;
    let den = r.i64()?;
    if den <= 0 {
        return Err(out_of_range("a glue ratio", den as u32));
    }
    Ok(prelum_box::GlueSetting {
        sign,
        order,
        ratio: Ratio::new(num, den),
    })
}

// ---------------------------------------------------------------- nodes

pub(crate) fn write_node(w: &mut Writer, node: &Node) {
    match node {
        Node::HList(b) => {
            w.u8(0);
            write_nodes(w, &b.list);
            w.i32(b.dims.width);
            w.i32(b.dims.height);
            w.i32(b.dims.depth);
            w.i32(b.shift);
            write_setting(w, &b.setting);
        }
        Node::VList(b) => {
            w.u8(1);
            write_nodes(w, &b.list);
            w.i32(b.dims.width);
            w.i32(b.dims.height);
            w.i32(b.dims.depth);
            w.i32(b.shift);
            write_setting(w, &b.setting);
        }
        Node::Rule(rule) => {
            w.u8(2);
            w.i32(rule.dims.width);
            w.i32(rule.dims.height);
            w.i32(rule.dims.depth);
        }
        Node::Glyph(g) => {
            w.u8(3);
            w.u16(g.font);
            w.u32(g.ch);
            w.i32(g.dims.width);
            w.i32(g.dims.height);
            w.i32(g.dims.depth);
        }
        Node::Glue(g) => {
            w.u8(4);
            write_box_glue(w, g);
        }
        Node::Kern(v) => {
            w.u8(5);
            w.i32(*v);
        }
        Node::Penalty(v) => {
            w.u8(6);
            w.i32(*v);
        }
        Node::Discretionary(d) => {
            w.u8(7);
            write_nodes(w, &d.pre);
            write_nodes(w, &d.post);
            write_nodes(w, &d.replace);
            w.u32(d.replace_count);
        }
        Node::Ligature(l) => {
            w.u8(8);
            w.u16(l.font);
            w.u32(l.ch);
            w.i32(l.dims.width);
            w.i32(l.dims.height);
            w.i32(l.dims.depth);
            w.u8(l.boundaries);
            w.u32(u32::try_from(l.components.len()).expect("a ligature has at most 64 characters"));
            for &c in &l.components {
                w.u8(c);
            }
        }
        Node::Word(word) => {
            w.u8(18);
            w.u16(word.font);
            w.u32(u32::try_from(word.chars.len()).expect("a word has at most 4 Gi characters"));
            for &ch in &word.chars {
                w.u32(ch);
            }
            w.i32(word.dims.width);
            w.i32(word.dims.height);
            w.i32(word.dims.depth);
            w.u8(u8::from(word.right_to_left));
            w.u32(u32::try_from(word.glyphs.len()).expect("a word has at most 4 Gi glyphs"));
            for glyph in &word.glyphs {
                w.u16(glyph.glyph);
                w.i32(glyph.advance);
                w.i32(glyph.x_offset);
                w.i32(glyph.y_offset);
                w.u32(glyph.cluster);
            }
        }
        Node::Ins(ins) => {
            w.u8(9);
            w.u8(ins.class);
            w.i32(ins.height);
            write_box_glue(w, &ins.split_top);
            w.i32(ins.split_depth);
            w.i32(ins.float_cost);
            write_nodes(w, &ins.list);
        }
        Node::Mark(m) => {
            w.u8(11);
            w.u16(m.class);
            write_plain_tokens(w, &m.text);
        }
        Node::Special(s) => {
            w.u8(12);
            w.blob(&s.text);
        }
        Node::Adjust(list) => {
            w.u8(13);
            write_nodes(w, list);
        }
        Node::Write(x) => {
            w.u8(14);
            w.i32(x.stream);
            write_plain_tokens(w, &x.tokens);
        }
        Node::Leaders(l) => {
            w.u8(10);
            w.u8(match l.kind {
                prelum_box::LeaderKind::Normal => 0,
                prelum_box::LeaderKind::Centered => 1,
                prelum_box::LeaderKind::Expanded => 2,
            });
            write_box_glue(w, &l.glue);
            write_node(w, &l.leader);
        }
        Node::SavePos => w.u8(15),
        Node::Math(m) => {
            w.u8(16);
            w.u8(u8::from(m.before));
            w.i32(m.width);
        }
        Node::Dir(kind) => {
            w.u8(19);
            w.u8(kind.code());
        }
        Node::Tag(id) => {
            w.u8(17);
            w.u32(*id);
        }
    }
}

fn write_nodes(w: &mut Writer, list: &[Node]) {
    w.u32(u32::try_from(list.len()).expect("a list is shorter than 4 Gi elements"));
    for node in list {
        write_node(w, node);
    }
}

fn read_nodes(r: &mut Reader<'_>, interner: &Interner) -> Result<Vec<Node>, FormatError> {
    let n = r.u32()? as usize;
    if n > r.remaining() {
        return Err(FormatError::Truncated);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(read_node(r, interner)?);
    }
    Ok(out)
}

pub(crate) fn read_node(r: &mut Reader<'_>, interner: &Interner) -> Result<Node, FormatError> {
    Ok(match r.u8()? {
        0 => Node::HList(HList {
            list: read_nodes(r, interner)?,
            dims: prelum_box::Dimensions::new(r.i32()?, r.i32()?, r.i32()?),
            shift: r.i32()?,
            setting: read_setting(r)?,
        }),
        1 => Node::VList(VList {
            list: read_nodes(r, interner)?,
            dims: prelum_box::Dimensions::new(r.i32()?, r.i32()?, r.i32()?),
            shift: r.i32()?,
            setting: read_setting(r)?,
        }),
        2 => Node::Rule(prelum_box::Rule {
            dims: prelum_box::Dimensions::new(r.i32()?, r.i32()?, r.i32()?),
        }),
        3 => Node::Glyph(prelum_box::Glyph::new(
            r.u16()?,
            r.u32()?,
            prelum_box::Dimensions::new(r.i32()?, r.i32()?, r.i32()?),
        )),
        4 => Node::Glue(read_box_glue(r)?),
        5 => Node::Kern(r.i32()?),
        6 => Node::Penalty(r.i32()?),
        8 => {
            let font = r.u16()?;
            let ch = r.u32()?;
            let dims = prelum_box::Dimensions::new(r.i32()?, r.i32()?, r.i32()?);
            let boundaries = r.u8()?;
            let n = r.u32()? as usize;
            if n > r.remaining() {
                return Err(FormatError::Truncated);
            }
            let mut components = Vec::with_capacity(n);
            for _ in 0..n {
                components.push(r.u8()?);
            }
            Node::ligature(font, ch, dims, components, boundaries)
        }
        7 => Node::Discretionary(Box::new(Discretionary {
            pre: read_nodes(r, interner)?,
            post: read_nodes(r, interner)?,
            replace: read_nodes(r, interner)?,
            replace_count: r.u32()?,
        })),
        9 => Node::ins(prelum_box::Ins::new(
            r.u8()?,
            read_nodes(r, interner)?,
            r.i32()?,
            read_box_glue(r)?,
            r.i32()?,
            r.i32()?,
        )),
        10 => {
            let kind = match r.u8()? {
                0 => prelum_box::LeaderKind::Normal,
                1 => prelum_box::LeaderKind::Centered,
                2 => prelum_box::LeaderKind::Expanded,
                tag => return Err(bad("a leader kind", tag)),
            };
            let glue = read_box_glue(r)?;
            let leader = read_node(r, interner)?;
            Node::leaders(kind, glue, leader)
        }
        12 => {
            let n = r.u32()? as usize;
            if n > r.remaining() {
                return Err(FormatError::Truncated);
            }
            Node::special(r.bytes(n)?.to_vec())
        }
        14 => {
            let stream = r.i32()?;
            let tokens = read_tokens(r, interner)?
                .into_iter()
                .map(|(token, _)| token)
                .collect();
            Node::write(stream, tokens)
        }
        13 => Node::Adjust(read_nodes(r, interner)?),
        15 => Node::SavePos,
        17 => Node::Tag(r.u32()?),
        16 => Node::Math(prelum_box::MathNode {
            before: r.u8()? != 0,
            width: r.i32()?,
        }),
        19 => {
            let code = r.u8()?;
            Node::Dir(prelum_box::DirKind::from_code(code).ok_or(FormatError::Malformed {
                what: "direction kind",
            })?)
        }
        18 => {
            let font = r.u16()?;
            let n = r.u32()? as usize;
            if n > r.remaining() {
                return Err(FormatError::Truncated);
            }
            let mut chars = Vec::with_capacity(n);
            for _ in 0..n {
                chars.push(r.u32()?);
            }
            let dims = prelum_box::Dimensions::new(r.i32()?, r.i32()?, r.i32()?);
            let right_to_left = r.u8()? != 0;
            let n = r.u32()? as usize;
            // Eighteen bytes a glyph, so a count larger than the bytes left
            // is truncated input rather than an allocation to make.
            if n > r.remaining() / 18 {
                return Err(FormatError::Truncated);
            }
            let mut glyphs = Vec::with_capacity(n);
            for _ in 0..n {
                glyphs.push(prelum_box::ShapedGlyph {
                    glyph: r.u16()?,
                    advance: r.i32()?,
                    x_offset: r.i32()?,
                    y_offset: r.i32()?,
                    cluster: r.u32()?,
                });
            }
            Node::word(font, chars, glyphs, dims, right_to_left)
        }
        11 => {
            let class = r.u16()?;
            let text = read_tokens(r, interner)?
                .into_iter()
                .map(|(token, _)| token)
                .collect();
            Node::Mark(Box::new(prelum_box::Mark { class, text }))
        }
        tag => return Err(bad("a node", tag)),
    })
}

// ---------------------------------------------------------------- codes

pub(crate) fn write_codes(w: &mut Writer, eqtb: &prelum_expand::Eqtb) {
    for kind in Code::ALL {
        for ch in 0..=255u8 {
            w.i32(eqtb.code(*kind, ch));
        }
    }
    // The part of `\lccode`, `\uccode` and `\sfcode` above 255: xetex keeps
    // those tables by scalar (xetex.web:5654), so a format that set a wide
    // mapping has to come back with it.
    for kind in [Code::Lower, Code::Upper, Code::SpaceFactor] {
        let wide = eqtb.wide_codes(kind);
        w.u32(u32::try_from(wide.len()).expect("fewer than 4 Gi entries"));
        for (&ch, &value) in wide {
            w.u32(ch);
            w.i32(value);
        }
    }
    // XeTeX's scalar-keyed tables are part of the image too: a format that
    // set \Umathcode for a character above 255 has to come back with it.
    let math = eqtb.wide_math_codes();
    w.u32(u32::try_from(math.len()).expect("fewer than 4 Gi entries"));
    for (&ch, &value) in math {
        w.u32(ch);
        w.u32(value);
    }
    let del = eqtb.wide_del_codes();
    w.u32(u32::try_from(del.len()).expect("fewer than 4 Gi entries"));
    for (&ch, &value) in del {
        w.u32(ch);
        w.u32(value);
    }
    let inter = eqtb.inter_char_toks_map();
    w.u32(u32::try_from(inter.len()).expect("fewer than 4 Gi entries"));
    for (&key, tokens) in inter {
        w.u32(key);
        write_tokens(w, tokens);
    }
}

pub(crate) fn read_codes(
    r: &mut Reader<'_>,
    eqtb: &mut prelum_expand::Eqtb,
    interner: &Interner,
) -> Result<(), FormatError> {
    for kind in Code::ALL {
        for ch in 0..=255u8 {
            eqtb.set_code(*kind, ch, r.i32()?, true);
        }
    }
    for kind in [Code::Lower, Code::Upper, Code::SpaceFactor] {
        let wide = r.u32()?;
        for _ in 0..wide {
            let ch = r.u32()?;
            let value = r.i32()?;
            eqtb.restore_wide_code(kind, ch, value);
        }
    }
    let math = r.u32()?;
    for _ in 0..math {
        let ch = r.u32()?;
        let value = r.u32()?;
        eqtb.restore_wide_math(ch, value);
    }
    let del = r.u32()?;
    for _ in 0..del {
        let ch = r.u32()?;
        let value = r.u32()?;
        eqtb.restore_wide_del(ch, value);
    }
    let inter = r.u32()?;
    for _ in 0..inter {
        let key = r.u32()?;
        let tokens = read_tokens(r, interner)?;
        eqtb.restore_inter_char_toks(key, tokens);
    }
    Ok(())
}
