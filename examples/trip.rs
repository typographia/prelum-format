//! Run the two passes of trip.tex and print the second pass transcript.
//!
//! The second pass is the interesting one: it loads the format the first
//! pass dumped, so every line the format established is already in place
//! and the transcript holds only what the source does after the dump.
//! Diff it against `trip.log` to find the next divergence:
//!
//! ```text
//! cargo run -p prelum-format --example trip -- refs/.../trip.tex 205 > out.txt
//! ```

use prelum_expand::{FontSource, Interpreter, Stop};
use prelum_format::{load, save};
use prelum_input::{BytesSource, CatcodeTable};

struct DirFonts(std::path::PathBuf);

impl FontSource for DirFonts {
    fn read(&mut self, name: &[u8]) -> Option<Vec<u8>> {
        let mut path = self.0.clone();
        path.push(format!("{}.tfm", String::from_utf8_lossy(name)));
        std::fs::read(path).ok()
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: trip <trip.tex> [lines]");
    let lines: usize = args
        .next()
        .map_or(205, |n| n.parse().expect("a line count"));
    let path = std::path::PathBuf::from(path);
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../refs/engines/tectonic/tests/trip");

    let mut first = Interpreter::new(CatcodeTable::plain());
    if fonts.exists() {
        first.set_font_source(Box::new(DirFonts(fonts.clone())));
    }
    first.push_source(Box::new(
        BytesSource::from_path(&path).expect("trip.tex is readable"),
    ));
    assert_eq!(first.run(), Stop::Dumped, "the first pass dumps");
    let bytes = save(&first);

    let mut second = load(&bytes).expect("the dump loads");
    if fonts.exists() {
        second.set_font_source(Box::new(DirFonts(fonts)));
    }
    let text = std::fs::read(&path).expect("trip.tex is readable");
    let mut prefix = Vec::new();
    for line in text.split_inclusive(|b| *b == b'\n').take(lines) {
        prefix.extend_from_slice(line);
    }
    second.push_source(Box::new(BytesSource::new("trip.tex", prefix)));
    second.run();
    print!("{}", second.take_transcript());
}
