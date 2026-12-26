//! Render the UI offscreen (no window, no GPU) and write PNG previews.
//!
//! ```text
//! cargo run -p wheelsync-ui --example screenshots --features demo -- ../reports/ui
//! ```

use std::path::{Path, PathBuf};
use wheelsync_ui::demo::{self, Scene};
use wheelsync_ui::offscreen::{Image, Offscreen};
use wheelsync_ui::theme::Palette;
use wheelsync_ui::{DEFAULT_WINDOW, WheelsyncApp};

fn write_png(path: &Path, img: &Image) {
    let file = std::fs::File::create(path).expect("create png");
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(file),
        img.width as u32,
        img.height as u32,
    );
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    enc.write_header()
        .unwrap()
        .write_image_data(&img.rgba)
        .unwrap();
    println!("wrote {} ({}x{})", path.display(), img.width, img.height);
}

/// Run a few frames so layout settles, then rasterise the last one.
fn shoot(app: &mut WheelsyncApp, off: &mut Offscreen, frames: usize) -> Image {
    for _ in 0..frames - 1 {
        off.frame(vec![], |ui| app.show(ui));
    }
    let out = off.frame(vec![], |ui| app.show(ui));
    off.rasterize(out, Palette::DARK.bg)
}

fn main() {
    let out_dir = PathBuf::from(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "reports/ui".into()),
    );
    std::fs::create_dir_all(&out_dir).unwrap();
    // Shown in the Settings window; never written (nothing clicks Save).
    let conf = PathBuf::from("~/.local/share/wheelsync/tools.conf");
    let [w, h] = DEFAULT_WINDOW;

    // 1. Performing: both decks, library, an active download.
    let d = demo::build(Scene::Performing, conf.clone());
    let mut off = Offscreen::new(w, h, 1.0);
    let mut app = demo::app(&d, &off.ctx);
    app.preview_select(4);
    app.preview_download(
        "Night Drive (Extended Mix) — Lumen Avenue",
        64.0,
        2_350_000.0,
    );
    write_png(
        &out_dir.join("01-performing.png"),
        &shoot(&mut app, &mut off, 6),
    );

    // 2. Settings over the same view.
    app.preview_settings();
    write_png(
        &out_dir.join("02-settings.png"),
        &shoot(&mut app, &mut off, 6),
    );

    // 3. YouTube search results.
    let mut off = Offscreen::new(w, h, 1.0);
    let mut app = demo::app(&d, &off.ctx);
    app.preview_youtube("night drive", demo::youtube_results("night drive"));
    app.preview_download("Night Drive (Extended Mix)", 37.0, 1_180_000.0);
    write_png(
        &out_dir.join("03-youtube.png"),
        &shoot(&mut app, &mut off, 6),
    );

    // 5. Auto-DJ mid-transition.
    let mut off = Offscreen::new(w, h, 1.0);
    let mut app = demo::app(&d, &off.ctx);
    app.preview_autodj(demo::autodj_status());
    write_png(
        &out_dir.join("05-autodj.png"),
        &shoot(&mut app, &mut off, 6),
    );

    // 6. Mix Coach: practice sessions and a report card.
    let mut off = Offscreen::new(w, h, 1.0);
    let mut app = demo::app(&d, &off.ctx);
    let (rows, report) = demo::coach_sessions();
    app.preview_coach(rows, report);
    write_png(&out_dir.join("06-coach.png"), &shoot(&mut app, &mut off, 6));

    // 7–9. Mix Coach Phase 1: progress dashboard, drills, guided first mix.
    let mut off = Offscreen::new(w, h, 1.0);
    let mut app = demo::app(&d, &off.ctx);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    demo::seed_coach_history(&d.deps.library.lock().unwrap(), now);
    app.preview_coach_mode("progress");
    write_png(
        &out_dir.join("07-coach-progress.png"),
        &shoot(&mut app, &mut off, 6),
    );
    app.preview_coach_mode("drills");
    write_png(
        &out_dir.join("08-coach-drills.png"),
        &shoot(&mut app, &mut off, 6),
    );
    app.preview_coach_mode("sessions");
    app.preview_guided();
    write_png(
        &out_dir.join("09-coach-guided.png"),
        &shoot(&mut app, &mut off, 6),
    );

    // 10–12. Mix Coach Phase 2: course, lesson report card, share card.
    let mut off = Offscreen::new(w, h, 1.0);
    let mut app = demo::app(&d, &off.ctx);
    app.preview_coach_mode("course");
    write_png(
        &out_dir.join("10-coach-course.png"),
        &shoot(&mut app, &mut off, 6),
    );
    let (mut rows, report) = demo::coach_sessions();
    rows[0].lesson_id = Some("phrasing.clean_exit".into());
    let card = wheelsync_coach::share::share_card(&rows[0], &report);
    app.preview_coach_mode("sessions");
    app.preview_coach(rows, report);
    write_png(
        &out_dir.join("11-coach-lesson-report.png"),
        &shoot(&mut app, &mut off, 6),
    );
    write_png(
        &out_dir.join("12-share-card.png"),
        &wheelsync_ui::share_card::render(&card, &wheelsync_ui::theme::Theme::default()),
    );

    // Phase 3: an imported mix, scored from the audio alone (Tier 1) and with its
    // source tracks aligned (Tier 2), and the import dialog.
    let tmp = std::env::temp_dir().join("wheelsync-demo-import");
    let _ = std::fs::remove_dir_all(&tmp);
    let mut files = None;
    for (aligned, name) in [
        (false, "13-coach-imported-tier1.png"),
        (true, "14-coach-imported-tier2.png"),
    ] {
        let (rows, report, set, sources) = demo::imported_session(&tmp, aligned);
        app.preview_coach(rows, report);
        write_png(&out_dir.join(name), &shoot(&mut app, &mut off, 6));
        // Scrolled down to the transition card.
        app.preview_coach_scroll(240.0);
        let scrolled = name.replace(".png", "-card.png");
        write_png(&out_dir.join(scrolled), &shoot(&mut app, &mut off, 6));
        app.preview_coach_scroll(0.0);
        files = Some((set, sources));
    }
    let (set, sources) = files.unwrap();
    app.preview_import(tmp.clone(), set, sources);
    write_png(
        &out_dir.join("15-coach-import-dialog.png"),
        &shoot(&mut app, &mut off, 6),
    );
    let _ = std::fs::remove_dir_all(&tmp);

    // 4. First run: empty library, nothing connected.
    let first = demo::build(Scene::FirstRun, conf);
    let mut off = Offscreen::new(w, h, 1.0);
    let mut app = WheelsyncApp::with_context(&off.ctx, first.deps.clone());
    app.preview_link_status(first.link.clone());
    write_png(
        &out_dir.join("04-first-run.png"),
        &shoot(&mut app, &mut off, 6),
    );
}
