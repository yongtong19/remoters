//! `remoters-icon-render <in.svg> <out.png> <WIDTH>[xHEIGHT]`
//!
//! Rasterizes an SVG with resvg, scaling the document to the requested pixel size.
use resvg::{tiny_skia, usvg};

fn main() {
    if let Err(error) = run() {
        eprintln!("remoters-icon-render: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output, size] = args.as_slice() else {
        return Err("usage: remoters-icon-render <in.svg> <out.png> <WIDTH>[xHEIGHT]".into());
    };
    let data = std::fs::read(input).map_err(|e| format!("read {input}: {e}"))?;
    let mut options = usvg::Options::default();
    if data.windows(5).any(|w| w == b"<text") {
        options.fontdb_mut().load_system_fonts();
    }
    let tree = usvg::Tree::from_data(&data, &options).map_err(|e| format!("parse {input}: {e}"))?;
    let doc = tree.size();
    let (width, height) = match size.split_once('x') {
        Some((w, h)) => (parse(w)?, parse(h)?),
        None => {
            let w = parse(size)?;
            (w, ((w as f32) * doc.height() / doc.width()).round() as u32)
        }
    };
    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("invalid output size")?;
    let transform = tiny_skia::Transform::from_scale(
        width as f32 / doc.width(),
        height as f32 / doc.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap.save_png(output).map_err(|e| format!("write {output}: {e}"))
}

fn parse(value: &str) -> Result<u32, String> {
    value.parse().map_err(|_| format!("invalid size `{value}`"))
}
