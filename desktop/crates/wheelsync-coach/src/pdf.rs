//! Report export as PDF, without a PDF dependency: the Markdown report is laid out as
//! text on A4 pages with the PDF base-14 fonts (Helvetica family + Courier, which every
//! PDF reader has built in, so nothing is embedded), WinAnsi-encoded. Handles what
//! [`crate::report::SessionReport::to_markdown`] emits: `#`/`##` headings, paragraphs,
//! `-` bullets, `>` notes, pipe tables and `**bold**`/`*em*`/`` `code` `` (markers are
//! dropped). PDF 1.4, uncompressed — small reports, readable anywhere.

const PAGE_W: f32 = 595.0;
const PAGE_H: f32 = 842.0;
const MARGIN: f32 = 56.0;
const TEXT_W: f32 = PAGE_W - 2.0 * MARGIN;

/// Helvetica advance widths (1/1000 em) for ASCII 32..=126 (Adobe AFM).
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278,
    278, // ' '..'/'
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, // 0-9
    278, 278, 584, 584, 584, 556, 1015, // ':'..'@'
    667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667,
    611, 722, 667, 944, 667, 667, 611, // A-Z
    278, 278, 278, 469, 556, 333, // '['..'`'
    556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500,
    278, 556, 500, 722, 500, 500, 500, // a-z
    334, 260, 334, 584, // '{'..'~'
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Font {
    Regular,
    Bold,
    Italic,
    Mono,
}

impl Font {
    fn name(self) -> &'static str {
        match self {
            Font::Regular => "F1",
            Font::Bold => "F2",
            Font::Italic => "F3",
            Font::Mono => "F4",
        }
    }
}

/// Width of WinAnsi bytes at `size` pt.
fn width(bytes: &[u8], font: Font, size: f32) -> f32 {
    let units: f32 = bytes
        .iter()
        .map(|&b| match font {
            Font::Mono => 600.0,
            _ => {
                let w = if (32..=126).contains(&b) {
                    HELVETICA[(b - 32) as usize] as f32
                } else {
                    600.0
                };
                // Bold is wider than regular; a margin keeps wrapping inside the page.
                if font == Font::Bold { w * 1.08 } else { w }
            }
        })
        .sum();
    units * size / 1000.0
}

/// Text to WinAnsi (CP1252) bytes; characters it lacks become ASCII stand-ins.
pub fn win_ansi(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{20}'..='\u{7e}' => out.push(c as u8),
            '\u{a0}'..='\u{ff}' => out.push(c as u32 as u8),
            '•' => out.push(0x95),
            '–' => out.push(0x96),
            '—' => out.push(0x97),
            '…' => out.push(0x85),
            '‘' => out.push(0x91),
            '’' => out.push(0x92),
            '“' => out.push(0x93),
            '”' => out.push(0x94),
            '€' => out.push(0x80),
            '→' => out.extend_from_slice(b"->"),
            '←' => out.extend_from_slice(b"<-"),
            '≥' => out.extend_from_slice(b">="),
            '≤' => out.extend_from_slice(b"<="),
            '−' => out.push(b'-'),
            '⚠' => out.push(b'!'),
            '\t' => out.push(b' '),
            _ => out.push(b'?'),
        }
    }
    out
}

/// A PDF string literal body: `(`, `)` and `\` escaped.
fn escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    for &b in bytes {
        if matches!(b, b'(' | b')' | b'\\') {
            out.push(b'\\');
        }
        out.push(b);
    }
    out
}

/// Greedy word wrap of WinAnsi bytes to `max_w` points.
fn wrap(bytes: &[u8], font: Font, size: f32, max_w: f32) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut line: Vec<u8> = Vec::new();
    for word in bytes.split(|b| *b == b' ').filter(|w| !w.is_empty()) {
        let candidate = if line.is_empty() {
            word.to_vec()
        } else {
            [line.as_slice(), b" ", word].concat()
        };
        if width(&candidate, font, size) <= max_w || line.is_empty() {
            line = candidate;
            // A single word wider than the line is hard-split.
            while width(&line, font, size) > max_w && line.len() > 1 {
                let mut cut = line.len() - 1;
                while cut > 1 && width(&line[..cut], font, size) > max_w {
                    cut -= 1;
                }
                lines.push(line[..cut].to_vec());
                line = line[cut..].to_vec();
            }
        } else {
            lines.push(std::mem::take(&mut line));
            line = word.to_vec();
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Drop inline Markdown markers.
fn plain(s: &str) -> String {
    s.replace("**", "")
        .replace('`', "")
        .replace(" *", " ")
        .replace("* ", " ")
        .replace("*:", ":")
}

struct Layout {
    pages: Vec<Vec<u8>>,
    y: f32,
}

impl Layout {
    fn new() -> Layout {
        Layout {
            pages: vec![Vec::new()],
            y: PAGE_H - MARGIN,
        }
    }

    fn line(&mut self, x: f32, bytes: &[u8], font: Font, size: f32) {
        let lead = size * 1.35;
        if self.y - lead < MARGIN {
            self.pages.push(Vec::new());
            self.y = PAGE_H - MARGIN;
        }
        self.y -= lead;
        let page = self.pages.last_mut().unwrap();
        page.extend_from_slice(
            format!("BT /{} {size} Tf {x:.2} {:.2} Td (", font.name(), self.y).as_bytes(),
        );
        page.extend_from_slice(&escape(bytes));
        page.extend_from_slice(b") Tj ET\n");
    }

    fn para(&mut self, text: &str, font: Font, size: f32, indent: f32, bullet: bool) {
        let bytes = win_ansi(&plain(text));
        for (i, l) in wrap(&bytes, font, size, TEXT_W - indent)
            .into_iter()
            .enumerate()
        {
            if bullet && i == 0 {
                self.line(MARGIN + indent - 10.0, &[0x95], Font::Regular, size);
                self.y += size * 1.35; // same baseline as the text
            }
            self.line(MARGIN + indent, &l, font, size);
        }
    }

    fn gap(&mut self, pts: f32) {
        self.y -= pts;
    }

    fn table(&mut self, rows: &[Vec<String>]) {
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        let size = 8.5;
        let max_chars = (TEXT_W / (0.6 * size)) as usize;
        let mut widths = vec![0usize; cols];
        for r in rows {
            for (i, c) in r.iter().enumerate() {
                widths[i] = widths[i].max(win_ansi(c).len());
            }
        }
        // Shrink the last column to fit the page.
        let fixed: usize = widths
            .iter()
            .take(cols.saturating_sub(1))
            .map(|w| w + 2)
            .sum();
        if let Some(last) = widths.last_mut() {
            *last = (*last).min(max_chars.saturating_sub(fixed).max(8));
        }
        for (ri, r) in rows.iter().enumerate() {
            let cells: Vec<Vec<u8>> = (0..cols)
                .map(|i| win_ansi(r.get(i).map_or("", String::as_str)))
                .collect();
            // Wrap the last column; others are short (axis names, scores).
            let last = cells.last().cloned().unwrap_or_default();
            let last_lines: Vec<Vec<u8>> = if last.is_empty() {
                vec![vec![]]
            } else {
                last.chunks(widths[cols - 1].max(1))
                    .map(<[u8]>::to_vec)
                    .collect()
            };
            for (li, tail) in last_lines.iter().enumerate() {
                let mut line = Vec::new();
                for (i, w) in widths.iter().enumerate().take(cols - 1) {
                    let c = if li == 0 {
                        cells[i].clone()
                    } else {
                        Vec::new()
                    };
                    line.extend_from_slice(&c);
                    line.resize(line.len() + (w + 2).saturating_sub(c.len()), b' ');
                }
                line.extend_from_slice(tail);
                // Monospace keeps the columns aligned (header included).
                self.line(MARGIN, &line, Font::Mono, size);
            }
            if ri == 0 {
                let rule = vec![b'-'; widths.iter().map(|w| w + 2).sum::<usize>().min(max_chars)];
                self.line(MARGIN, &rule, Font::Mono, size);
            }
        }
    }
}

fn table_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|c| plain(c.trim()))
        .collect()
}

fn is_rule(line: &str) -> bool {
    line.trim().trim_matches('|').split('|').all(|c| {
        let c = c.trim();
        !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':'))
    })
}

/// Lay out `markdown` and write a PDF document.
pub fn markdown_to_pdf(markdown: &str, title: &str) -> Vec<u8> {
    let mut lay = Layout::new();
    let lines: Vec<&str> = markdown.lines().collect();
    let mut i = 0;
    let mut para = String::new();
    let flush = |lay: &mut Layout, para: &mut String| {
        if !para.trim().is_empty() {
            lay.para(para.trim(), Font::Regular, 10.0, 0.0, false);
            lay.gap(4.0);
        }
        para.clear();
    };
    while i < lines.len() {
        let l = lines[i];
        let t = l.trim_end();
        if t.starts_with('|') {
            flush(&mut lay, &mut para);
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                if !is_rule(lines[i]) {
                    rows.push(table_cells(lines[i]));
                }
                i += 1;
            }
            lay.table(&rows);
            lay.gap(6.0);
            continue;
        }
        if let Some(h) = t.strip_prefix("# ") {
            flush(&mut lay, &mut para);
            lay.para(h, Font::Bold, 18.0, 0.0, false);
            lay.gap(6.0);
        } else if let Some(h) = t.strip_prefix("## ") {
            flush(&mut lay, &mut para);
            lay.gap(6.0);
            lay.para(h, Font::Bold, 13.0, 0.0, false);
            lay.gap(3.0);
        } else if let Some(h) = t.strip_prefix("### ") {
            flush(&mut lay, &mut para);
            lay.para(h, Font::Bold, 11.0, 0.0, false);
        } else if let Some(b) = t.strip_prefix("- ") {
            flush(&mut lay, &mut para);
            lay.para(b, Font::Regular, 10.0, 14.0, true);
        } else if let Some(q) = t.strip_prefix("> ") {
            flush(&mut lay, &mut para);
            lay.para(q, Font::Italic, 10.0, 8.0, false);
            lay.gap(3.0);
        } else if t.trim().is_empty() {
            flush(&mut lay, &mut para);
        } else {
            if !para.is_empty() {
                para.push(' ');
            }
            para.push_str(t.trim());
        }
        i += 1;
    }
    flush(&mut lay, &mut para);
    write_pdf(&lay.pages, title)
}

fn write_pdf(pages: &[Vec<u8>], title: &str) -> Vec<u8> {
    let n = pages.len();
    // Objects: 1 catalog, 2 pages, 3..=6 fonts, 7 info, then (page, content) per page.
    let first_page = 8;
    let mut objs: Vec<Vec<u8>> = Vec::new();
    objs.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids: Vec<String> = (0..n)
        .map(|p| format!("{} 0 R", first_page + 2 * p))
        .collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")).into_bytes());
    for base in [
        "Helvetica",
        "Helvetica-Bold",
        "Helvetica-Oblique",
        "Courier",
    ] {
        objs.push(
            format!(
                "<< /Type /Font /Subtype /Type1 /BaseFont /{base} /Encoding /WinAnsiEncoding >>"
            )
            .into_bytes(),
        );
    }
    let mut info = b"<< /Producer (Wheelsync Mix Coach) /Title (".to_vec();
    info.extend_from_slice(&escape(&win_ansi(title)));
    info.extend_from_slice(b") >>");
    objs.push(info);
    for (p, content) in pages.iter().enumerate() {
        let content_id = first_page + 2 * p + 1;
        objs.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W} {PAGE_H}] \
                 /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> >> \
                 /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"\nendstream");
        objs.push(stream);
    }
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::with_capacity(objs.len());
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 7 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    /// The xref table points at every object's header and startxref at the table.
    fn check_structure(pdf: &[u8]) -> usize {
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let sx = find(pdf, b"startxref\n").unwrap();
        let tail = std::str::from_utf8(&pdf[sx + 10..]).unwrap();
        let xref: usize = tail.lines().next().unwrap().parse().unwrap();
        assert!(pdf[xref..].starts_with(b"xref\n"));
        let table = std::str::from_utf8(&pdf[xref..sx]).unwrap();
        let mut lines = table.lines().skip(1);
        let count: usize = lines
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        lines.next(); // free entry
        for (i, l) in lines.take(count - 1).enumerate() {
            let off: usize = l[..10].parse().unwrap();
            let head = format!("{} 0 obj\n", i + 1);
            assert!(pdf[off..].starts_with(head.as_bytes()), "object {}", i + 1);
        }
        // Stream lengths match.
        let mut at = 0;
        while let Some(p) = find(&pdf[at..], b"<< /Length ") {
            let s = at + p + 11;
            let end = s + pdf[s..].iter().position(|b| *b == b' ').unwrap();
            let len: usize = std::str::from_utf8(&pdf[s..end]).unwrap().parse().unwrap();
            let data = end + b" >>\nstream\n".len();
            assert!(pdf[data + len..].starts_with(b"\nendstream"));
            at = data + len;
        }
        let c = find(pdf, b"/Count ").unwrap() + 7;
        let e = c + pdf[c..].iter().position(|b| *b == b' ').unwrap();
        std::str::from_utf8(&pdf[c..e]).unwrap().parse().unwrap()
    }

    #[test]
    fn short_reports_are_one_valid_page() {
        let md = "# Practice mix\n\nLength 3:30 · overall **72**/100\n\n## Transition 1 · 0:30–0:45\n\n| Axis | Score | Measured |\n|---|---:|---|\n| Dead air | 100 | No gaps (none) |\n\n- *Dead air:* Start earlier → now\n\n> ⚠ Likely key clash: 8A → 2B\n";
        let pdf = markdown_to_pdf(md, "Practice (mix)");
        assert_eq!(check_structure(&pdf), 1);
        assert!(find(&pdf, b"(Practice mix) Tj").is_some());
        assert!(
            find(&pdf, b"Length 3:30 \xb7 overall 72/100").is_some(),
            "middle dot in WinAnsi, bold markers gone"
        );
        assert!(
            find(&pdf, b"No gaps \\(none\\)").is_some(),
            "parentheses escaped"
        );
        assert!(find(&pdf, b"Start earlier -> now").is_some());
        assert!(find(&pdf, b"/Title (Practice \\(mix\\))").is_some());
        assert!(find(&pdf, b"|---").is_none(), "table rule rows dropped");
    }

    #[test]
    fn long_reports_flow_onto_more_pages_and_wrap() {
        let mut md = String::from("# Long\n\n");
        for i in 0..120 {
            md.push_str(&format!("- Finding number {i} with quite a lot of words that should wrap past the right margin of an A4 page at ten points\n"));
        }
        let pdf = markdown_to_pdf(&md, "Long");
        assert!(check_structure(&pdf) >= 4);
        let lines = wrap(&win_ansi(&"word ".repeat(60)), Font::Regular, 10.0, TEXT_W);
        assert!(lines.len() > 1);
        for l in &lines {
            assert!(width(l, Font::Regular, 10.0) <= TEXT_W);
        }
        let long = wrap(&vec![b'x'; 500], Font::Mono, 10.0, 100.0);
        assert!(long.len() > 1 && long.iter().all(|l| width(l, Font::Mono, 10.0) <= 100.0));
    }

    #[test]
    fn text_maps_to_win_ansi() {
        assert_eq!(win_ansi("a·b–c—d•é"), b"a\xb7b\x96c\x97d\x95\xe9");
        assert_eq!(win_ansi("≥3 → ⚠ 日"), b">=3 -> ! ?");
        assert_eq!(escape(b"(a\\b)"), b"\\(a\\\\b\\)");
        assert_eq!(plain("**bold** and `code`"), "bold and code");
    }
}
