//! Format files: what \dump writes and what a load restores.
//!
//! Test names follow the obligations in spec/format.allium.

use prelum_box::Node;
use prelum_expand::eqtb::{Code, DimenPar, GluePar, IntPar, ToksPar, REGISTERS};
use prelum_expand::{DiagnosticKind, FileSink, FileSource, FontSource, Interpreter, Meaning, Stop};
use prelum_font_tfm::Tfm;
use prelum_format::{load, save, FormatError, MAGIC};
use prelum_input::{BytesSource, Catcode, CatcodeTable, NameKind, Personality};

struct Cmr10;

impl FontSource for Cmr10 {
    fn read(&mut self, name: &[u8]) -> Option<Vec<u8>> {
        if name != b"cmr10" {
            return None;
        }
        std::fs::read(tfm_path()).ok()
    }
}

fn tfm_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../refs/engines/texlive-source/texk/dvipdfm-x/tests/cmr10.tfm")
}

fn engine(src: &str) -> Interpreter {
    let mut it = Interpreter::plain(CatcodeTable::plain());
    it.set_font_source(Box::new(Cmr10));
    it.push_source(Box::new(BytesSource::new("test", src.as_bytes().to_vec())));
    it.run();
    it
}

fn reload(it: &Interpreter) -> Interpreter {
    load(&save(it)).expect("the format loads")
}

/// Feed more input to a loaded engine, and return what it printed.
fn run_more(it: &mut Interpreter, src: &str) -> String {
    it.push_source(Box::new(BytesSource::new("after", src.as_bytes().to_vec())));
    it.run();
    it.take_transcript()
}

/// The tokens of a list, without the spans a format deliberately drops.
fn tokens(list: &[prelum_input::Spanned]) -> Vec<prelum_input::Token> {
    list.iter().map(|(t, _)| *t).collect()
}

fn meaning(it: &Interpreter, name: &[u8]) -> Meaning {
    let interner = it.expander().lexer().interner();
    let cs = interner
        .names()
        .find(|(_, n, _)| *n == name)
        .expect("a name")
        .0;
    it.expander().eqtb().get(cs)
}

/// FNV-1a, 64 bits, so a test can repair a header after editing a payload.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

// ---------------------------------------------------------------- state

#[test]
fn rule_success_every_name_keeps_its_namespace() {
    // `\csname a\endcsname` spells the control symbol `\a` (tex.web:7783),
    // so the hashed one-character name this test needs is made directly:
    // it is what a format written by another engine may hold, and the load
    // has to keep it apart from the control symbol.
    let mut it = engine(r"\def\a{1}");
    let hashed = it
        .expander_mut()
        .lexer_mut()
        .interner_mut()
        .intern_multi(b"a");
    it.expander_mut()
        .eqtb_mut()
        .set(hashed, Meaning::Relax, true);
    let mut back = reload(&it);
    let found: Vec<(NameKind, Meaning)> = back
        .expander()
        .lexer()
        .interner()
        .names()
        .filter(|(_, n, _)| *n == b"a")
        .map(|(cs, _, kind)| (kind, back.expander().eqtb().get(cs)))
        .collect();
    assert_eq!(found.len(), 2, "one control symbol and one hashed name");
    assert_eq!(found[0].0, NameKind::Single);
    assert_eq!(found[1].0, NameKind::Multi);
    assert_ne!(found[0].1, found[1].1, "the two meanings stay apart");
    // The control symbol is the macro; the hashed name is `\relax`.
    assert_eq!(run_more(&mut back, r"\message{\a}"), "1");
    assert_eq!(run_more(&mut back, r"\message{\csname a\endcsname}"), "1");
}

#[test]
fn rule_success_every_meaning_round_trips() {
    let src = r#"\def\x{1}\let\y=\relax\countdef\c=1\dimendef\d=2
        \font\f=cmr10 \chardef\g=65 \let\h=a \mathchardef\m="2A
        \toksdef\t=3 \skipdef\s=4 \muskipdef\u=5
        \let\p=\tolerance \let\q=\parindent \let\r=\parskip
        \let\e=\everypar \let\z=\hbox \let\n=\undefined"#;
    let it = engine(src);
    let back = reload(&it);
    for name in [
        b"x".as_slice(),
        b"y",
        b"c",
        b"d",
        b"f",
        b"g",
        b"h",
        b"m",
        b"t",
        b"s",
        b"u",
        b"p",
        b"q",
        b"r",
        b"e",
        b"z",
        b"n",
    ] {
        assert_eq!(meaning(&it, name), meaning(&back, name), "{name:?}");
    }
}

#[test]
fn rule_success_a_macro_body_loses_its_source_position() {
    let it = engine(r"\def\x#1{a#1}");
    let back = reload(&it);
    let Meaning::Macro(id) = meaning(&back, b"x") else {
        panic!("x is a macro");
    };
    let body = &back.expander().eqtb().macro_(id).body;
    assert_eq!(body.len(), 2);
    assert!(body.iter().all(|(_, span)| span.is_synthetic()));
    // The body itself survives.
    let tokens: Vec<String> = body.iter().map(|(t, _)| format!("{t:?}")).collect();
    assert!(tokens[0].contains("Char('a'"), "{tokens:?}");
    assert!(tokens[1].contains("Param(1)"), "{tokens:?}");
}

#[test]
fn rule_success_every_register_keeps_its_value() {
    let src = r"\count0=-5 \count255=7 \dimen3=12.5pt
        \skip4=3pt plus 2pt minus 1pt \muskip5=2mu
        \toks6={a\b} \lccode`A=97 \sfcode`A=1000 \mathcode`A=20000
        \delcode`A=300 \uccode`A=98
        \tolerance=200 \parindent=15pt \parskip=4pt plus 1fil
        \everypar={x}\hsize=100pt";
    let it = engine(src);
    let back = reload(&it);
    let (a, b) = (it.expander().eqtb(), back.expander().eqtb());
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("256");
        assert_eq!(a.count(i), b.count(i), "count {i}");
        assert_eq!(a.dimen(i), b.dimen(i), "dimen {i}");
        assert_eq!(tokens(a.toks(i)), tokens(b.toks(i)), "toks {i}");
        assert_eq!(a.skip(i), b.skip(i), "skip {i}");
        assert_eq!(a.mu_skip(i), b.mu_skip(i), "muskip {i}");
    }
    for p in IntPar::ALL {
        assert_eq!(a.int_par(*p), b.int_par(*p), "{:?}", p.name());
    }
    for p in DimenPar::ALL {
        assert_eq!(a.dimen_par(*p), b.dimen_par(*p), "{:?}", p.name());
    }
    for p in GluePar::ALL {
        assert_eq!(a.glue_par(*p), b.glue_par(*p), "{:?}", p.name());
    }
    for p in ToksPar::ALL {
        assert_eq!(
            tokens(a.toks_par(*p)),
            tokens(b.toks_par(*p)),
            "{:?}",
            p.name()
        );
    }
    for kind in Code::ALL {
        for ch in 0..=255u8 {
            assert_eq!(a.code(*kind, ch), b.code(*kind, ch), "{} {ch}", kind.name());
        }
    }
}

#[test]
fn rule_success_an_every_job_runs_when_the_run_starts() {
    // `main_control` begins by reading `\everyjob` (tex.web:20041), so the
    // list a format carries runs before the document, and only for the run's
    // one start: a second source does not start a second job.
    let it = engine(r"\everyjob{\advance\count254 by 1}");
    let mut back = reload(&it);
    assert_eq!(run_more(&mut back, r"\message{\the\count254}"), "1");
    assert_eq!(run_more(&mut back, r"\message{\the\count254}"), "1");
}

#[test]
fn rule_success_an_enhancement_is_disabled_by_a_dump() {
    // e-TeX disables every enhancement at dump time (etex.ch:3232), so the
    // switch comes back off however the writing run left it.
    let it = engine(r"\TeXXeTstate=1");
    let mut back = reload(&it);
    assert_eq!(
        back.expander().eqtb().int_par(IntPar::TeXXeTstate),
        0,
        "a dump never carries an enhancement switch on"
    );
    // The loaded run can enable it again.
    assert_eq!(
        run_more(&mut back, r"\TeXXeTstate=1 \message{\the\TeXXeTstate}"),
        "1"
    );
}

#[test]
fn rule_success_the_catcodes_survive() {
    let it = engine(r"\catcode`~=13 \catcode`A=11 \endlinechar=10");
    let back = reload(&it);
    let (a, b) = (it.expander().lexer(), back.expander().lexer());
    for ch in 0..=255u8 {
        assert_eq!(
            a.catcodes().get(u32::from(ch)),
            b.catcodes().get(u32::from(ch)),
            "{ch}"
        );
    }
    assert_eq!(a.endlinechar(), b.endlinechar());
    assert_eq!(b.catcodes().get(u32::from(b'~')), Catcode::Active);
}

#[test]
fn rule_success_every_font_keeps_its_char_codes() {
    if !tfm_path().exists() {
        return;
    }
    let it = engine(r"\font\a=cmr10 \lpcode\a`a=100 \efcode\a`b=900");
    let back = reload(&it);
    let (a, b) = (it.expander().eqtb(), back.expander().eqtb());
    assert_eq!(a.font(1).char_codes, b.font(1).char_codes);
    assert!(!a.font(1).char_codes.is_empty(), "the test sets codes");
}

#[test]
fn rule_success_every_font_keeps_its_metrics() {
    if !tfm_path().exists() {
        return;
    }
    let it = engine(r"\font\a=cmr10 \fontdimen8\a=3pt \hyphenchar\a=`\-");
    let back = reload(&it);
    let (a, b) = (it.expander().eqtb(), back.expander().eqtb());
    assert_eq!(a.font_count(), b.font_count());
    for i in 0..a.font_count() {
        let i = u16::try_from(i).expect("few fonts");
        assert_eq!(a.font(i), b.font(i), "font {i}");
    }
    let tfm = b
        .font(1)
        .metrics
        .as_ref()
        .expect("cmr10")
        .tfm()
        .expect("a TFM image");
    let bytes = std::fs::read(tfm_path()).expect("cmr10.tfm");
    let original = Tfm::parse(&bytes).expect("a valid TFM");
    assert_eq!(
        tfm.char_info(u16::from(b'A')).expect("A").width,
        original.char_info(u16::from(b'A')).expect("A").width
    );
}

#[test]
fn rule_success_the_hyphenation_tables_survive() {
    let it = engine(r"\patterns{a1b}\hyphenation{ab-cd}");
    let back = reload(&it);
    for lang in 0..prelum_hyphen::LANGUAGES {
        let lang = u8::try_from(lang).expect("fewer than 256 languages");
        assert_eq!(
            it.hyphenation().patterns(lang),
            back.hyphenation().patterns(lang)
        );
        assert_eq!(
            it.hyphenation().exceptions(lang),
            back.hyphenation().exceptions(lang)
        );
    }
    assert!(!back.hyphenation().patterns(0).is_empty());
    assert_eq!(back.hyphenation().exceptions(0).len(), 1);
}

#[test]
fn rule_success_a_box_register_keeps_its_list() {
    if !tfm_path().exists() {
        return;
    }
    let it = engine(r"\setbox0=\hbox to 20pt{A\kern 2pt B}\setbox1=\vbox{\copy0\copy0}");
    let back = reload(&it);
    let (a, b) = (it.expander().eqtb(), back.expander().eqtb());
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("256");
        assert_eq!(a.box_register(i), b.box_register(i), "box {i}");
    }
    assert!(b.box_register(1).is_some());
}

#[test]
fn rule_success_a_mark_survives_a_dump() {
    let it = engine(r"\setbox0=\vbox{\mark{a}\hbox{}}");
    let back = reload(&it);
    let (a, b) = (it.expander().eqtb(), back.expander().eqtb());
    for i in 0..REGISTERS {
        let i = u16::try_from(i).expect("256");
        assert_eq!(a.box_register(i), b.box_register(i), "box {i}");
    }
    assert!(b.box_register(0).is_some());
}

#[test]
fn rule_success_every_mark_class_survives_a_dump() {
    // The mark node's class is part of the box list: classes above 255 and
    // the maximum e-TeX class must survive the 16-bit encoding.
    let it = engine(r"\setbox0=\vbox{\marks300{a}\marks32767{b}\hbox{}}");
    let back = reload(&it);
    let before = it.expander().eqtb().box_register(0).cloned();
    let after = back.expander().eqtb().box_register(0).cloned();
    assert_eq!(before, after);
    let Some(Node::VList(v)) = after else {
        panic!("box 0 is a vbox");
    };
    let classes: Vec<u16> = v
        .list
        .iter()
        .filter_map(|node| match node {
            Node::Mark(m) => Some(m.class),
            _ => None,
        })
        .collect();
    assert_eq!(classes, [300, 32767]);
}

#[test]
fn rule_success_every_mark_classes_state_survives_a_dump() {
    // The current marks for class 0 live in the token parameters; the
    // sparse non-zero classes must travel in their own section, including
    // the split marks of the last \vsplit (etex.ch:5807, 5849).
    let it = engine(
        r"\vsize=200pt
          \marks0{z}\marks1{alpha}\marks2{one}\hbox{A}\penalty-10000
          \marks1{beta}\marks2{two}\hbox{B}\penalty-10000
          \marks1{gamma}\hbox{C}\penalty-10000
          \setbox0=\vbox{\marks1{s}\marks2{t}\hbox{\vrule height 6pt}}
          \setbox1=\vsplit0 to 6pt",
    );
    let mut back = reload(&it);
    let line = run_more(
        &mut back,
        r"\message{[\topmark][\firstmark][\botmark]%
                    [\topmarks1][\firstmarks1][\botmarks1]%
                    [\topmarks2][\firstmarks2][\botmarks2]%
                    [\splitfirstmarks1][\splitbotmarks1]%
                    [\splitfirstmarks2][\splitbotmarks2]}",
    );
    assert_eq!(
        line,
        "[z][z][z][beta][gamma][gamma][two][two][two][s][s][t][t]"
    );
}

// ---------------------------------------------------------------- refusal

#[test]
fn rule_success_a_format_from_another_engine_is_refused() {
    let it = engine(r"\def\x{1}");
    let mut bytes = save(&it);
    // The engine hash sits after the magic and the version.
    let at = MAGIC.len() + 4;
    bytes[at] ^= 0xff;
    assert_eq!(load(&bytes).err(), Some(FormatError::Engine));
}

#[test]
fn rule_success_a_corrupt_format_is_refused() {
    let it = engine(r"\def\x{1}");
    let good = save(&it);

    let mut wrong_magic = good.clone();
    wrong_magic[0] = b'X';
    assert_eq!(load(&wrong_magic).err(), Some(FormatError::NotAFormat));

    assert_eq!(load(&good[..20]).err(), Some(FormatError::Truncated));

    let mut flipped = good.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 0xff;
    assert!(matches!(load(&flipped), Err(FormatError::Checksum { .. })));

    // A catcode of 255 is not a catcode.  The checksum is repaired so that the
    // section reader is what refuses the file, not the header.
    let mut bad_catcode = good.clone();
    // The catcode section ends with 256 codes, the sparse count and the
    // endline character, so the last of the 256 is seven bytes from the end.
    let at = bad_catcode.len() - 7;
    bad_catcode[at] = 255;
    let payload_at = MAGIC.len() + 4 + 8 + 1 + 4 + 8;
    let sum = fnv1a(&bad_catcode[payload_at..]);
    bad_catcode[MAGIC.len() + 4 + 8 + 1 + 4..payload_at].copy_from_slice(&sum.to_be_bytes());
    assert!(matches!(
        load(&bad_catcode),
        Err(FormatError::Malformed { .. })
    ));
}

// ---------------------------------------------------------------- dump

#[test]
fn rule_success_a_dump_ends_the_run() {
    let it = engine(r"\message{before}\dump\message{after}");
    assert_eq!(it.stop(), Some(Stop::Dumped));
    assert!(it.transcript().contains("before"));
    assert!(!it.transcript().contains("after"));
    // The state is still dumpable, which is what a host does next.
    assert!(save(&it).len() > 33);
}

#[test]
fn rule_success_a_dump_inside_a_group_is_refused() {
    for src in [r"{\dump}", r"\hbox{\dump}"] {
        let it = engine(src);
        assert_eq!(it.stop(), Some(Stop::EndOfInput), "{src}");
        assert!(
            it.diagnostics()
                .iter()
                .any(|d| d.kind == DiagnosticKind::CantDumpInGroup),
            "{src}"
        );
    }
}

// ---------------------------------------------------------------- trip

struct DirFonts(std::path::PathBuf);

impl FontSource for DirFonts {
    fn read(&mut self, name: &[u8]) -> Option<Vec<u8>> {
        let mut path = self.0.clone();
        path.push(format!("{}.tfm", String::from_utf8_lossy(name)));
        std::fs::read(path).ok()
    }
}

fn trip_path() -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../refs/engines/texlive-source/texk/web2c/triptrap/trip.tex");
    path.exists().then_some(path)
}

fn trip_fonts() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../refs/engines/tectonic/tests/trip")
}

/// The files `trip.tex` writes and reads again: it builds `tripos.tex` with
/// `\openout` and three `\write`s, closes it inside a `\shipout`, and
/// `\input`s it again at line 211.  Both passes share one map, so the second
/// pass reads what the document wrote.
#[derive(Clone, Default)]
struct TripFiles(std::rc::Rc<std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>>>);

impl FileSource for TripFiles {
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        let map = self.0.borrow();
        // `\input` adds `.tex` when the name has no extension, as the CLI's
        // search does; `\openout` wrote the file with one.
        map.get(name)
            .or_else(|| map.get(&format!("{name}.tex")))
            .cloned()
    }
}

impl FileSink for TripFiles {
    fn write(&mut self, name: &str, text: &str) -> bool {
        self.0
            .borrow_mut()
            .insert(name.to_string(), text.as_bytes().to_vec());
        true
    }
}

fn trip_engine(path: &std::path::Path) -> Interpreter {
    let mut it = Interpreter::new(CatcodeTable::plain());
    let fonts = trip_fonts();
    if fonts.exists() {
        it.set_font_source(Box::new(DirFonts(fonts)));
    }
    it.push_source(Box::new(
        BytesSource::from_path(path).expect("trip.tex is readable"),
    ));
    it
}

/// The first pass dumps; the second pass loads the dump, skips everything the
/// format established, and runs the rest of `trip.tex` to the end.
///
/// Reaching the end of the input is not the same as passing the trip test:
/// `trip.tex` is written to provoke a specific transcript, and this engine
/// still reports fewer complaints than the reference log (see
/// `docs/notes/trip.md`).  What this pins is that no construct stops the run
/// any more, so the transcript is the next thing to compare.
#[test]
fn trip_dumps_and_the_dump_carries_the_second_pass() {
    let Some(path) = trip_path() else {
        return;
    };
    let files = TripFiles::default();
    let mut first = trip_engine(&path);
    first.set_file_source(Box::new(files.clone()));
    first.set_file_sink(Box::new(files.clone()));
    assert_eq!(first.run(), Stop::Dumped);
    let bytes = save(&first);

    let mut second = load(&bytes).expect("trip.fmt loads");
    second.set_file_source(Box::new(files.clone()));
    second.set_file_sink(Box::new(files.clone()));
    let fonts = trip_fonts();
    if fonts.exists() {
        second.set_font_source(Box::new(DirFonts(fonts)));
    }
    second.push_source(Box::new(
        BytesSource::from_path(&path).expect("trip.tex is readable"),
    ));
    assert_eq!(second.run(), Stop::EndOfInput);
    // PRELUM_TRIP_DIAGS prints the whole complaint sequence, for diffing
    // against trip.log's `!` lines (see docs/notes/trip.md).
    if std::env::var_os("PRELUM_TRIP_DIAGS").is_some() {
        for (i, line) in second.complaints().iter().enumerate() {
            eprintln!("DIAG {i}: {line}");
        }
        // The byte offset names where a diagnostic came from; trip.tex's own
        // errors name the line, so print that too.
        let source = std::fs::read(&path).unwrap_or_default();
        for (i, diagnostic) in second.diagnostics().iter().enumerate() {
            let at = (diagnostic.span.start as usize).min(source.len());
            let line = source[..at].iter().filter(|&&b| b == b'\n').count() + 1;
            eprintln!("AT {i}: line {line}: {}", diagnostic.kind);
        }
    }
    if let Some(path) = std::env::var_os("PRELUM_TRIP_TRACE") {
        std::fs::write(path, second.transcript()).expect("the transcript is written");
    }
    // The document is an error test on purpose: silence would be the bug.
    assert!(!second.diagnostics().is_empty());
    // The first complaints must agree with trip.log (TeX appends "." to
    // every error line, which this engine's bare messages omit).  The fifth
    // is the "! OK." that \showlists prints (tex.web:23729).  The rest of
    // the transcript is still the frontier; see docs/notes/trip.md.
    let first = &second.complaints()[..5];
    assert_eq!(
        first,
        [
            "Bad number (-7)",
            "Missing number, treated as zero",
            "Insertions can only be added to a vbox",
            "Infinite glue shrinkage inserted from \\skip100",
            "OK",
        ]
    );
}

#[test]
fn rule_success_a_format_keeps_its_personality() {
    let mut it = Interpreter::plain_with_personality(Personality::XeTeX, CatcodeTable::plain());
    it.push_source(Box::new(BytesSource::new("test", b"\\relax".to_vec())));
    it.run();
    let loaded = reload(&it);
    assert_eq!(loaded.personality(), Personality::XeTeX);
}

#[test]
fn rule_success_a_wide_catcode_survives_a_dump() {
    // The sparse part of the table is state (docs/08 F7): a format that
    // made U+1F600 active has to come back with it active.
    let mut it = Interpreter::plain_with_personality(Personality::XeTeX, CatcodeTable::plain());
    it.push_source(Box::new(BytesSource::new(
        "test",
        "\\catcode`\u{1F600}=13".as_bytes().to_vec(),
    )));
    it.run();
    let loaded = reload(&it);
    assert_eq!(
        loaded.expander().lexer().catcodes().get(0x1F600),
        Catcode::Active
    );
}

#[test]
fn rule_success_wide_case_codes_survive_a_dump() {
    // The part of the case tables above 255 is state too: xetex keeps
    // `\lccode`, `\uccode` and `\sfcode` by scalar (xetex.web:5654), and
    // `load-unicode-data` fills them while latex.ltx is building.
    let mut it =
        Interpreter::plain_with_personality(Personality::XeTeX, CatcodeTable::plain());
    it.push_source(Box::new(BytesSource::new(
        "test",
        "\\lccode\"10FFFF=\"10FFFE \\uccode\"10FFFF=\"10FFFD \\sfcode\"10FFFF=999"
            .as_bytes()
            .to_vec(),
    )));
    it.run();
    let mut back = reload(&it);
    let out = run_more(
        &mut back,
        "\\message{[\\the\\lccode\"10FFFF][\\the\\uccode\"10FFFF][\\the\\sfcode\"10FFFF]}",
    );
    assert_eq!(out, "[1114110][1114109][999]");
}

#[test]
fn rule_success_a_wide_math_code_survives_a_dump() {
    // The scalar-keyed math table is state (docs/08 F11's rule for catcodes
    // applies here too): a format written after \Umathcode has to restore
    // both the entry and the wide \Umathchardef meaning.
    let mut it =
        Interpreter::plain_with_personality(Personality::XeTeX, CatcodeTable::plain());
    it.push_source(Box::new(BytesSource::new(
        "test",
        "\\Umathcode`A=7 1 65 \\Umathcodenum`\u{1F600}=39845953 \\Umathchardef\\w=0 2 65 \\XeTeXinterchartoks 1 2={ab}".as_bytes().to_vec(),
    )));
    it.run();
    let mut back = reload(&it);
    let out = run_more(
        &mut back,
        "\\message{[\\the\\Umathcodenum`A][\\the\\Umathcodenum`\u{1F600}][\\the\\w][\\the\\XeTeXinterchartoks 1 2]}",
    );
    assert_eq!(out, "[31457345][39845953][33554497][ab]");
}

#[test]
fn rule_success_the_saved_hyphenation_codes_travel() {
    // `\savinghyphcodes` keeps the \lccode values with the patterns
    // (etex.ch:6230); a loaded format must hyphenate with them even though
    // its current \lccode no longer maps `a`.
    if !tfm_path().exists() {
        return;
    }
    let it = engine(
        r"\font\a=cmr10 \a \savinghyphcodes=1 \lccode`a=`a \patterns{a1a} \lccode`a=0",
    );
    let saved = *it
        .hyphenation()
        .hyph_codes(0)
        .expect("the patterns saved the codes");
    let back = reload(&it);
    assert_eq!(back.hyphenation().hyph_codes(0).copied(), Some(saved));
    assert_eq!(saved[usize::from(b'a')], b'a');
    assert_eq!(back.expander().eqtb().code(Code::Lower, b'a'), 0);
}

#[test]
fn rule_success_partokenname_travels_in_the_format() {
    let it = engine(r"\catcode`\_=11 \partokenname\_par \dump");
    assert_eq!(it.stop(), Some(Stop::Dumped));
    let mut back = reload(&it);
    let src = concat!(
        "\\let\\origpar=\\par ",
        "\\let\\_par=\\origpar ",
        "\\def\\par{\\message{WRONG}} ",
        "\\def\\_par{\\message{PAR}\\origpar} ",
        "a\n\nb"
    );
    let out = run_more(&mut back, src);
    assert_eq!(out, "PAR");
}

// ------------------------------------------------------- the format source

/// `plain.tex` served as a file, so a test builds a format the way `-ini`
/// does: from the source, under INITEX's catcode table.
struct PlainFromDisk;

impl FileSource for PlainFromDisk {
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        let name = name.strip_suffix(".tex").unwrap_or(name);
        if name != "plain" {
            return None;
        }
        std::fs::read(plain_tex_path()).ok()
    }
}

fn plain_tex_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../prelum-expand/plain.tex")
}

#[test]
fn rule_success_a_format_build_installs_plain_from_its_file() {
    // INITEX makes every character "other" except `\`, `%`, space,
    // end-of-line and the letters (tex.web:4838), so `{`, `}` and `#` are
    // ordinary characters until a format assigns them.  A format source
    // that does not make those assignments can only run under a host that
    // pre-sets the table, which is what this test forbids: the file is read
    // under INITEX and must leave the state plain needs.
    let mut it = Interpreter::with_personality(Personality::PdfTeX, CatcodeTable::initex());
    it.set_file_source(Box::new(PlainFromDisk));
    it.push_source(Box::new(BytesSource::new(
        "<ini>",
        b"\\input plain\\dump".to_vec(),
    )));
    assert_eq!(it.run(), Stop::Dumped, "the build ends with \\dump");

    let catcodes = it.expander().lexer().catcodes();
    assert_eq!(catcodes.get(u32::from(b'{')), Catcode::BeginGroup);
    assert_eq!(catcodes.get(u32::from(b'}')), Catcode::EndGroup);
    assert_eq!(catcodes.get(u32::from(b'#')), Catcode::Parameter);
    assert_eq!(catcodes.get(u32::from(b'$')), Catcode::MathShift);
    assert_eq!(catcodes.get(u32::from(b'&')), Catcode::AlignTab);
    assert!(
        matches!(meaning(&it, b"matrix"), Meaning::Macro(_)),
        "a macro from plain.tex is defined by the build"
    );

    // And the format carries that state: a load serves the same macros under
    // the same catcodes.
    let back = reload(&it);
    assert_eq!(
        back.expander().lexer().catcodes().get(u32::from(b'{')),
        Catcode::BeginGroup
    );
    assert!(matches!(meaning(&back, b"matrix"), Meaning::Macro(_)));
}