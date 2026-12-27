//! Screenshot galleries: gallery scripts run at each screen size, their
//! shots drawn as PNG images, and a static viewer beside them.
//!
//! A gallery script drives the app into the states it shows, and records each
//! of them with `canopy.shot`. The gallery reads the shots from the report of
//! the evaluation, so a script that fails keeps those that it took. It ignores
//! the value that the script returns. One page of the viewer holds the images
//! of one shot ID at every size.
//!
//! A run of named scripts updates only their pages: the pages and failures of
//! the other scripts stay as the last run published them, while the font and
//! the scale stay the same.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs, io,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use canopy::{render::GraphicsCapabilities, script::ScriptShot};
use canopy_mcp::{EvalReport, ScreenSize, SuiteConfig, plan_suite};
use serde::{Deserialize, Serialize};

use crate::{
    config::GallerySettings,
    failure::write_indented,
    parse_screen,
    screenshot::{Screenshot, ScreenshotOptions},
    session::Session,
};

/// The viewer page. The manifest takes the place of [`PLACEHOLDER`].
const VIEWER: &str = include_str!("gallery.html");

/// The manifest slot of the viewer.
const PLACEHOLDER: &str = "/*GALLERY*/null";

/// The manifest file in the gallery directory.
const MANIFEST: &str = "gallery.json";

/// The gallery manifest, which the viewer reads.
#[derive(Serialize, Deserialize)]
struct Manifest {
    /// Viewer title.
    title: String,
    /// Generation time, in seconds since the Unix epoch.
    generated: u64,
    /// Font size of the images, before the scale.
    font_size: f32,
    /// Image pixels for each CSS pixel, so that images show at their size.
    scale: f32,
    /// Screen sizes: the sizes of the run, then other sizes of kept pages.
    sizes: Vec<String>,
    /// Pages, in script and shot order.
    pages: Vec<Page>,
    /// One section for each script, in script order.
    #[serde(default)]
    sections: Vec<Section>,
    /// Script runs that failed.
    failures: Vec<Failure>,
    /// Characters that the screenshot font lacks, in every image.
    missing_glyphs: Vec<char>,
}

/// One section of the viewer: the pages of one script.
#[derive(Serialize, Deserialize)]
struct Section {
    /// Script, relative to the suite.
    script: String,
    /// Heading, from the script's file name.
    title: String,
    /// What the script shows, from its leading comment.
    summary: Option<String>,
}

/// One page: the images of one shot at each size.
#[derive(Serialize, Deserialize)]
struct Page {
    /// Shot identity.
    id: String,
    /// Title.
    title: String,
    /// What the page shows.
    caption: Option<String>,
    /// Script that captured the page, relative to the suite.
    script: String,
    /// Images, in size order.
    shots: Vec<Image>,
}

/// One image file.
#[derive(Serialize, Deserialize)]
struct Image {
    /// Screen size as `WIDTHxHEIGHT`.
    size: String,
    /// File name in the gallery directory.
    file: String,
    /// Width in pixels.
    width: u32,
    /// Height in pixels.
    height: u32,
    /// Characters that the screenshot font lacks, which show as boxes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    missing: Vec<char>,
}

/// One failure of a script.
#[derive(Serialize, Deserialize)]
struct Failure {
    /// Script, relative to the suite.
    script: String,
    /// Screen size as `WIDTHxHEIGHT`, when the failure has one.
    size: Option<String>,
    /// What failed.
    message: String,
}

/// The pages and failures of one run, as the scripts produce them.
struct Run {
    /// Draws the captures.
    shooter: Screenshot,
    /// Directory that receives the images.
    staging: PathBuf,
    /// Pages in shot order.
    pages: Vec<Page>,
    /// Page index of each shot ID.
    index: HashMap<String, usize>,
    /// Failures.
    failures: Vec<Failure>,
}

impl Run {
    /// File the shots of the report of a script at a size. A script that fails
    /// keeps the shots that it took, and one that takes none is a failure.
    fn file(&mut self, script: &str, size: &str, report: &EvalReport) -> Result<()> {
        if !report.success() {
            self.fail(script, size, report.failure_text())?;
        } else if report.shots.is_empty() {
            self.fail(script, size, "the script takes no `canopy.shot`".to_owned())?;
        }
        for shot in &report.shots {
            if let Err(message) = self.add(script, size, shot) {
                self.fail(script, size, message)?;
            }
        }
        Ok(())
    }

    /// Record a failure of a script.
    fn fail(&mut self, script: &str, size: &str, message: String) -> Result<()> {
        write_indented(&mut io::stdout(), &message)?;
        self.failures.push(Failure {
            script: script.to_owned(),
            size: Some(size.to_owned()),
            message,
        });
        Ok(())
    }

    /// Draw one shot of a script at a size, and file it under its page. A
    /// shot that fails adds no page.
    fn add(&mut self, script: &str, size: &str, shot: &ScriptShot) -> Result<(), String> {
        check_id(&shot.id)?;
        if let Some(page) = self.index.get(&shot.id).map(|at| &self.pages[*at])
            && (page.script != script || page.shots.iter().any(|image| image.size == size))
        {
            return Err(format!("shot ID `{}` repeats", shot.id));
        }
        let png = self
            .shooter
            .png(&shot.capture)
            .map_err(|error| format!("shot `{}`: {error}", shot.id))?;
        let file = format!("{}-{size}.png", shot.id);
        fs::write(self.staging.join(&file), png.data)
            .map_err(|error| format!("write {file}: {error}"))?;
        let at = *self.index.entry(shot.id.clone()).or_insert_with(|| {
            self.pages.push(Page {
                id: shot.id.clone(),
                title: shot.title.clone().unwrap_or_else(|| shot.id.clone()),
                caption: shot.caption.clone(),
                script: script.to_owned(),
                shots: Vec::new(),
            });
            self.pages.len() - 1
        });
        self.pages[at].shots.push(Image {
            size: size.to_owned(),
            file,
            width: png.width,
            height: png.height,
            missing: png.missing,
        });
        Ok(())
    }
}

/// Run the gallery scripts at every size, and publish the images and the
/// viewer. Named scripts update only their pages. The gallery publishes even
/// when a run fails, and the failures show at the top of the viewer.
pub async fn run(
    session: &Session,
    settings: &GallerySettings,
    scripts: Vec<PathBuf>,
) -> Result<()> {
    let sizes = sizes(&settings.sizes)?;
    let partial = !scripts.is_empty();
    let mut suite = SuiteConfig::new(&settings.suite);
    suite.scripts = scripts;
    suite.timeout_ms = settings.timeout_ms;
    suite.frame_mode = settings.frame_mode;
    let plan = plan_suite(&suite)?;
    check_out(&settings.out)?;
    let staging = sibling(&settings.out, "staging")?;
    if staging.exists() {
        fs::remove_dir_all(&staging).with_context(|| format!("remove {}", staging.display()))?;
    }
    fs::create_dir_all(&staging).with_context(|| format!("create {}", staging.display()))?;

    let mut run = Run {
        shooter: Screenshot::new(ScreenshotOptions {
            font_size: settings.font_size,
            scale: settings.scale,
        })?,
        staging: staging.clone(),
        pages: Vec::new(),
        index: HashMap::new(),
        failures: Vec::new(),
    };
    let mut ran = BTreeSet::new();
    for script in plan {
        let name = script
            .path
            .strip_prefix(&settings.suite)
            .unwrap_or(&script.path)
            .display()
            .to_string();
        ran.insert(name.clone());
        for (label, screen) in &sizes {
            let mut request = script.request.clone();
            request.screen = Some(*screen);
            request.audit_frames = Some(true);
            request.graphics = Some(GraphicsCapabilities {
                kitty_placeholders: true,
                cell_pixels: Some(run.shooter.cell_pixels()),
            });
            let started = Instant::now();
            let report = session
                .eval(request)
                .await
                .with_context(|| format!("run gallery={name} size={label}"))?;
            let elapsed = started.elapsed().as_millis();
            let shots = report.shots.len();
            let verdict = if report.success() && shots > 0 {
                "PASS"
            } else {
                "FAIL"
            };
            println!("{verdict} gallery={name} size={label} ({elapsed}ms) {shots} shot(s)");
            run.file(&name, label, &report)?;
        }
    }

    let mut failed = run.failures.len();
    let mut manifest = Manifest {
        title: settings.title.clone(),
        generated: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
        font_size: settings.font_size,
        scale: settings.scale,
        sizes: sizes.into_iter().map(|(label, _)| label).collect(),
        pages: run.pages,
        sections: Vec::new(),
        failures: run.failures,
        missing_glyphs: Vec::new(),
    };
    if partial {
        failed += keep_others(&settings.out, &staging, &ran, &mut manifest)?;
    }
    finish(&mut manifest, &settings.suite);
    let json = serde_json::to_string_pretty(&manifest)?;
    fs::write(staging.join(MANIFEST), &json).context("write the manifest")?;
    // JSON holds `<` only in strings, where the escape keeps any text, such
    // as `</script>` or `<!--`, from ending the script element.
    let inline = json.replace('<', "\\u003c");
    fs::write(
        staging.join("index.html"),
        VIEWER.replace(PLACEHOLDER, &inline),
    )
    .context("write index.html")?;
    publish(&staging, &settings.out)?;

    let images: usize = manifest.pages.iter().map(|page| page.shots.len()).sum();
    println!(
        "gallery: {} page(s), {images} image(s) in {}",
        manifest.pages.len(),
        settings.out.join("index.html").display()
    );
    if !manifest.missing_glyphs.is_empty() {
        let glyphs: String = manifest.missing_glyphs.iter().collect();
        println!("warning: the screenshot font lacks {glyphs}");
    }
    if failed > 0 {
        bail!("{failed} gallery failure(s)");
    }
    Ok(())
}

/// Parse the screen sizes, and drop repeats.
fn sizes(texts: &[String]) -> Result<Vec<(String, ScreenSize)>> {
    let mut sizes: Vec<(String, ScreenSize)> = Vec::new();
    for text in texts {
        let screen = parse_screen(text).map_err(|error| anyhow!("gallery size: {error}"))?;
        if !sizes.iter().any(|(label, _)| label == text) {
            sizes.push((text.clone(), screen));
        }
    }
    Ok(sizes)
}

/// Keep the pages and the failures of the published gallery whose scripts
/// did not run, with their images. A gallery that is unreadable, or drawn
/// with another font size or scale, keeps nothing. A page whose images are
/// gone is dropped, and so is one whose shot ID this run took. That is a
/// failure of this run. Return the number of those failures.
fn keep_others(
    out: &Path,
    staging: &Path,
    ran: &BTreeSet<String>,
    manifest: &mut Manifest,
) -> Result<usize> {
    let Some(old) = fs::read_to_string(out.join(MANIFEST))
        .ok()
        .and_then(|text| serde_json::from_str::<Manifest>(&text).ok())
        .filter(|old| old.font_size == manifest.font_size && old.scale == manifest.scale)
    else {
        return Ok(0);
    };
    let mut repeats = 0;
    let owners: BTreeMap<String, String> = manifest
        .pages
        .iter()
        .map(|page| (page.id.clone(), page.script.clone()))
        .collect();
    for page in old.pages {
        if ran.contains(&page.script) {
            continue;
        }
        if let Some(owner) = owners.get(&page.id) {
            let message = format!("shot ID `{}` repeats in {}", page.id, page.script);
            write_indented(&mut io::stdout(), &message)?;
            manifest.failures.push(Failure {
                script: owner.clone(),
                size: None,
                message,
            });
            repeats += 1;
            continue;
        }
        if !page
            .shots
            .iter()
            .all(|image| out.join(&image.file).is_file())
        {
            continue;
        }
        for image in &page.shots {
            fs::copy(out.join(&image.file), staging.join(&image.file))
                .with_context(|| format!("keep {}", image.file))?;
        }
        manifest.pages.push(page);
    }
    // Scripts run in name order, and a script keeps the order of its shots.
    manifest.pages.sort_by(|a, b| a.script.cmp(&b.script));
    manifest.failures.extend(
        old.failures
            .into_iter()
            .filter(|failure| !ran.contains(&failure.script)),
    );
    Ok(repeats)
}

/// Derive the summaries of a manifest from its pages: the sizes that only
/// kept pages have, the characters that the font lacks, and one section for
/// each script with pages or failures, read from the script in `suite`.
fn finish(manifest: &mut Manifest, suite: &Path) {
    let scripts = manifest
        .pages
        .iter()
        .map(|page| &page.script)
        .chain(manifest.failures.iter().map(|failure| &failure.script))
        .collect::<BTreeSet<_>>();
    manifest.sections = scripts
        .into_iter()
        .map(|script| Section {
            script: script.clone(),
            title: section_title(script),
            summary: fs::read_to_string(suite.join(script))
                .ok()
                .and_then(|source| leading_comment(&source)),
        })
        .collect();
    let images = manifest.pages.iter().flat_map(|page| &page.shots);
    let mut missing = BTreeSet::new();
    for image in images {
        if !manifest.sizes.contains(&image.size) {
            manifest.sizes.push(image.size.clone());
        }
        missing.extend(image.missing.iter().copied());
    }
    manifest.missing_glyphs = missing.into_iter().collect();
}

/// Return the heading of a script: its file stem without an ordering prefix
/// such as `10_`, with spaces for separators and a capital first letter.
fn section_title(script: &str) -> String {
    let stem = Path::new(script).file_stem().map_or_else(
        || script.to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    let trimmed = stem.trim_start_matches(|c: char| c.is_ascii_digit());
    let name = match trimmed.strip_prefix(['_', '-']) {
        Some(rest) if trimmed.len() < stem.len() && !rest.is_empty() => rest,
        _ => stem.as_str(),
    };
    let words = name.replace(['_', '-'], " ");
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Return the leading `--` comment of a Luau script as one line, without the
/// directives such as `--!strict`, or `None` for a script without one.
fn leading_comment(source: &str) -> Option<String> {
    let lines = source
        .lines()
        .map(str::trim)
        .take_while(|line| line.starts_with("--") && !line.starts_with("--[["))
        .filter(|line| !line.starts_with("--!"))
        .map(|line| line.trim_start_matches('-').trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Check that a shot ID can name a file.
fn check_id(id: &str) -> Result<(), String> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "shot ID `{id}` must be ASCII letters, digits, `-`, and `_`"
        ))
    }
}

/// Fail when the output directory holds something other than a gallery,
/// which publishing would replace.
fn check_out(out: &Path) -> Result<()> {
    let empty = || fs::read_dir(out).is_ok_and(|mut entries| entries.next().is_none());
    if !out.exists() || out.join(MANIFEST).is_file() || (out.is_dir() && empty()) {
        return Ok(());
    }
    bail!(
        "{} is not a gallery, so the run will not replace it",
        out.display()
    )
}

/// Return the path beside `dir` with a suffix on its name.
fn sibling(dir: &Path, suffix: &str) -> Result<PathBuf> {
    let name = dir
        .file_name()
        .ok_or_else(|| anyhow!("gallery directory {} has no name", dir.display()))?;
    Ok(dir.with_file_name(format!("{}.{suffix}", name.to_string_lossy())))
}

/// Replace the published gallery with the staged one. The last gallery stays
/// in place until the new one is.
fn publish(staging: &Path, out: &Path) -> Result<()> {
    if !out.exists() {
        return fs::rename(staging, out).with_context(|| format!("publish {}", out.display()));
    }
    let old = sibling(out, "old")?;
    if old.exists() {
        fs::remove_dir_all(&old).with_context(|| format!("remove {}", old.display()))?;
    }
    fs::rename(out, &old).with_context(|| format!("move {}", out.display()))?;
    if let Err(error) = fs::rename(staging, out) {
        // A rename back that fails too leaves the last gallery in `old`.
        fs::rename(&old, out).ok();
        return Err(error).with_context(|| format!("publish {}", out.display()));
    }
    fs::remove_dir_all(&old).with_context(|| format!("remove {}", old.display()))
}

#[cfg(test)]
mod tests {
    use canopy::render::ScreenCapture;
    use canopy_mcp::{ExecutionMetadata, ScriptErrorInfo, ScriptErrorType, ScriptTiming};
    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

    /// A run that draws into `staging`.
    fn run_into(staging: PathBuf) -> Result<Run> {
        Ok(Run {
            shooter: Screenshot::new(ScreenshotOptions::default())?,
            staging,
            pages: Vec::new(),
            index: HashMap::new(),
            failures: Vec::new(),
        })
    }

    /// The report of a script that took a shot of one cell for each ID, and
    /// then failed when `failed` says so. It returns a list, as no script
    /// needs to.
    fn report(ids: &[&str], failed: bool) -> EvalReport {
        let shot = |id: &&str| ScriptShot {
            id: (*id).to_owned(),
            title: None,
            caption: None,
            capture: ScreenCapture {
                width: 1,
                height: 1,
                styles: Vec::new(),
                rows: vec![Vec::new()],
                graphics: Vec::new(),
                borders: Vec::new(),
            },
        };
        let outcome = if failed {
            Err(ScriptErrorInfo {
                error_type: ScriptErrorType::Runtime,
                kind: None,
                command: None,
                owner: None,
                message: "the app broke".to_owned(),
                traceback: None,
                screen: None,
            })
        } else {
            Ok(json!([{ "id": "returned" }]))
        };
        EvalReport {
            metadata: ExecutionMetadata::default(),
            outcome,
            logs: Vec::new(),
            assertions: Vec::new(),
            shots: ids.iter().map(shot).collect(),
            diagnostics: Vec::new(),
            timing: ScriptTiming::default(),
        }
    }

    #[test]
    fn sections_take_their_title_from_the_name_and_their_summary_from_the_comment() {
        assert_eq!(section_title("10_home.luau"), "Home");
        assert_eq!(section_title("notices.luau"), "Notices");
        assert_eq!(section_title("40-git_view.luau"), "Git view");
        assert_eq!(section_title("2024.luau"), "2024");
        assert_eq!(
            leading_comment("-- One line.\n-- Two lines.\nlocal x = 1\n-- later\n").as_deref(),
            Some("One line. Two lines.")
        );
        assert_eq!(leading_comment("local x = 1\n"), None);
        // A directive to the type checker is no text.
        assert_eq!(
            leading_comment("--!strict\n-- One line.\n").as_deref(),
            Some("One line.")
        );
        assert_eq!(leading_comment("--!nonstrict\nlocal x = 1\n"), None);
    }

    #[test]
    fn a_run_files_the_shots_of_each_report() -> Result<()> {
        let staging = tempdir()?;
        let mut run = run_into(staging.path().to_owned())?;
        run.file("a.luau", "80x24", &report(&["home", "menu"], false))?;
        run.file("a.luau", "120x36", &report(&["home"], false))?;
        let pages: Vec<_> = run
            .pages
            .iter()
            .map(|page| (page.id.as_str(), page.title.as_str(), page.shots.len()))
            .collect();
        assert_eq!(pages, [("home", "home", 2), ("menu", "menu", 1)]);
        assert!(staging.path().join("home-120x36.png").is_file());
        assert!(run.failures.is_empty());

        // A shot that repeats is a failure, and the others stay.
        run.file("b.luau", "80x24", &report(&["home", "other"], false))?;
        assert_eq!(run.failures.len(), 1);
        assert!(run.failures[0].message.contains("`home` repeats"));
        assert_eq!(run.pages.len(), 3);
        Ok(())
    }

    #[test]
    fn a_script_that_fails_keeps_its_shots() -> Result<()> {
        let staging = tempdir()?;
        let mut run = run_into(staging.path().to_owned())?;
        run.file("a.luau", "80x24", &report(&["home"], true))?;
        assert_eq!(run.pages.len(), 1);
        assert!(staging.path().join("home-80x24.png").is_file());
        assert_eq!(run.failures.len(), 1);
        assert_eq!(run.failures[0].message, "the app broke");
        Ok(())
    }

    #[test]
    fn a_script_that_takes_no_shot_fails() -> Result<()> {
        let staging = tempdir()?;
        let mut run = run_into(staging.path().to_owned())?;
        run.file("a.luau", "80x24", &report(&[], false))?;
        assert!(run.pages.is_empty());
        assert_eq!(run.failures.len(), 1);
        assert!(run.failures[0].message.contains("canopy.shot"));
        // A script that fails before its first shot has one failure, its own.
        run.file("b.luau", "80x24", &report(&[], true))?;
        assert_eq!(run.failures.len(), 2);
        assert_eq!(run.failures[1].message, "the app broke");
        Ok(())
    }

    #[test]
    fn a_shot_id_can_name_a_file() {
        assert!(check_id("landing-page_2").is_ok());
        assert!(check_id("../up").is_err());
        assert!(check_id("").is_err());
    }

    #[test]
    fn sizes_drop_repeats_and_reject_bad_sizes() {
        let texts = ["80x24", "120x36", "80x24"].map(String::from);
        let labels: Vec<_> = sizes(&texts)
            .expect("sizes")
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        assert_eq!(labels, ["80x24", "120x36"]);
        assert!(sizes(&["80".to_owned()]).is_err());
    }

    #[test]
    fn a_failed_shot_adds_no_page() -> Result<()> {
        let staging = tempdir()?;
        let mut run = run_into(staging.path().join("missing"))?;
        let report = report(&["a"], false);
        assert!(run.add("a.luau", "80x24", &report.shots[0]).is_err());
        assert!(run.pages.is_empty());
        Ok(())
    }

    #[test]
    fn a_shot_id_of_a_kept_page_is_a_failure_of_the_run() -> Result<()> {
        let root = tempdir()?;
        let out = root.path().join("gallery");
        fs::create_dir(&out)?;
        let page = |script: &str| Page {
            id: "home".to_owned(),
            title: "home".to_owned(),
            caption: None,
            script: script.to_owned(),
            shots: Vec::new(),
        };
        let manifest = |script: &str| Manifest {
            title: "Gallery".to_owned(),
            generated: 0,
            font_size: 16.0,
            scale: 1.0,
            sizes: Vec::new(),
            pages: vec![page(script)],
            sections: Vec::new(),
            failures: Vec::new(),
            missing_glyphs: Vec::new(),
        };
        let published = serde_json::to_string(&manifest("old.luau"))?;
        fs::write(out.join(MANIFEST), published)?;
        let mut drawn = manifest("new.luau");
        let ran = BTreeSet::from(["new.luau".to_owned()]);
        let repeats = keep_others(&out, root.path(), &ran, &mut drawn)?;
        assert_eq!(repeats, 1, "the run counts it, and fails");
        assert_eq!(drawn.pages.len(), 1);
        assert_eq!(drawn.failures[0].script, "new.luau");
        assert!(drawn.failures[0].message.contains("repeats in old.luau"));
        Ok(())
    }

    #[test]
    fn publishing_replaces_only_a_gallery() -> Result<()> {
        let root = tempdir()?;
        let out = root.path().join("gallery");
        check_out(&out)?;
        fs::create_dir(&out)?;
        check_out(&out)?;
        fs::write(out.join("notes.txt"), "keep me")?;
        assert!(check_out(&out).is_err(), "a directory of other files stays");
        fs::write(out.join(MANIFEST), "{}")?;
        check_out(&out)?;

        let staging = root.path().join("gallery.staging");
        fs::create_dir(&staging)?;
        fs::write(staging.join(MANIFEST), "new")?;
        publish(&staging, &out)?;
        assert_eq!(fs::read_to_string(out.join(MANIFEST))?, "new");
        assert!(!out.join("notes.txt").exists());
        assert!(!staging.exists() && !root.path().join("gallery.old").exists());
        Ok(())
    }
}
