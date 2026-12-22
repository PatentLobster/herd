//! `artifacts check`: load a page in a headless Chromium-family browser at
//! each width and colour scheme, measure it, take a full-height screenshot, cut tall pages into
//! tiles, and report layout problems and requests the page policy blocked.
//!
//! Every view goes through the server's frame page, and the page reports by `postMessage`: a
//! sandboxed page is another origin, so nothing outside can read it.

use crate::config::Config;
use crate::error::{Code, Error, Result};
use crate::probe::{self, Probe};
use crate::store::{Key, Store};
use crate::util;
use serde_json::Value;
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Blink's `preferredColorScheme` values.
const SCHEMES: [(&str, u8); 2] = [("light", 1), ("dark", 0)];
const MARK_OPEN: &str = "<script type=\"application/json\" id=\"__artifacts_measure\">";

#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// `<view>-<scheme>`, for example `desktop-light`.
    pub view: String,
    pub width: i64,
    pub height: i64,
    pub title: String,
    pub screenshot: Option<String>,
    pub tiles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub url: String,
    /// Where the pictures are.
    pub dir: String,
    /// Sorted, each once.
    pub problems: Vec<String>,
    pub views: Vec<View>,
}

/// The browser: `check.chrome` or `ARTIFACTS_CHROME`, two application paths, then three
/// names on `PATH`.
pub fn find_chrome(cfg: &Config) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if !cfg.chrome.is_empty() {
        candidates.push(crate::config::expand(&cfg.chrome, &cfg.home));
    }
    candidates.push(PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
    candidates.push(PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"));
    let path = cfg.env.get("PATH").unwrap_or("");
    for name in ["google-chrome", "chromium", "chromium-browser"] {
        candidates.extend(path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(name)));
    }
    candidates.into_iter().find(|c| c.is_file())
}

/// A browser profile under the system temp folder, made here and removed when dropped. This is
/// the one tree the crate deletes: nothing in the store or the state folder ever is.
pub struct Profile {
    path: PathBuf,
}

impl Profile {
    pub fn new(prefix: &str) -> std::io::Result<Profile> {
        let rand = util::hex(&util::random_bytes::<8>()?);
        let path = std::env::temp_dir().join(format!("{prefix}{}-{rand}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Profile { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The flags every headless run gets.
pub fn browser(chrome: &Path, profile: &Path, budget_ms: u32) -> Command {
    let mut cmd = Command::new(chrome);
    cmd.args(["--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run", "--no-default-browser-check"]);
    cmd.arg(format!("--user-data-dir={}", profile.display()));
    cmd.arg(format!("--virtual-time-budget={budget_ms}"));
    cmd
}

/// Make sure the server on the configured port is this store's.
pub fn require_server(store: &Store) -> Result<()> {
    let port = store.config().port;
    let down = |what: String| Err(Error::new(Code::ServerDown, what).hint("start it with `artifacts serve`"));
    match probe::ask(port) {
        Probe::Nothing => down(format!("no server answers on port {port}")),
        Probe::Other => down(format!("something that is not `artifacts` answers on port {port}")),
        Probe::Artifacts { store_id, .. } if store_id != store.store_id()? => {
            down(format!("the server on port {port} serves another store"))
        }
        Probe::Artifacts { .. } => Ok(()),
    }
}

/// The address of the frame page for one artifact.
fn frame_url(store: &Store, key: &Key, width: u32, mode: &str, height: u32) -> String {
    let src = format!("/a/{}/{}/", util::url_part(&key.category), util::url_part(&key.slug));
    format!("{}/_/check/frame?src={}&w={width}&mode={mode}&h={height}", store.config().base_url(), util::url_part(&src))
}

/// The measurement the frame page wrote into its document, out of `--dump-dom`'s output.
pub fn measurement(dom: &str) -> Option<Value> {
    let start = dom.find(MARK_OPEN)? + MARK_OPEN.len();
    let end = start + dom[start..].find("</script>")?;
    serde_json::from_str(&dom[start..end]).ok()
}

/// Files a former run wrote here: `<view>-<scheme>.png` and `<view>-<scheme>-<n>.png`.
fn is_result_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".png") else {
        return false;
    };
    let mut parts = stem.split('-');
    let view_ok =
        parts.next().is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    let scheme_ok = parts.next().is_some_and(|s| s == "light" || s == "dark");
    let tile_ok = parts.next().is_none_or(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    view_ok && scheme_ok && tile_ok && parts.next().is_none()
}

/// Crop a screenshot to `width` columns (the grey strip beside a narrow frame) and cut it into
/// tiles of `tile_h` rows when it is taller. Done in the program, row by row.
pub fn crop_and_tile(shot: &Path, width: u32, tile_h: u32, stem: &str) -> std::result::Result<Vec<String>, String> {
    let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", shot.display());
    let decoder = png::Decoder::new(BufReader::new(File::open(shot).map_err(|e| fail(&e))?));
    let mut reader = decoder.read_info().map_err(|e| fail(&e))?;
    let info = reader.info();
    let (w0, h0, color, depth) = (info.width, info.height, info.color_type, info.bit_depth);
    let bpp = info.bytes_per_pixel();
    let out_w = width.min(w0);
    let (crop, tile) = (w0 > out_w, h0 > tile_h);
    if info.interlaced || color == png::ColorType::Indexed || !(crop || tile) {
        return Ok(Vec::new());
    }
    let dir = shot.parent().unwrap_or(Path::new("."));
    let start =
        |path: &Path, height: u32| -> std::result::Result<png::StreamWriter<'static, BufWriter<File>>, String> {
            let mut enc = png::Encoder::new(BufWriter::new(File::create(path).map_err(|e| fail(&e))?), out_w, height);
            enc.set_color(color);
            enc.set_depth(depth);
            enc.write_header().and_then(|w| w.into_stream_writer()).map_err(|e| fail(&e))
        };
    let narrow_path = dir.join(format!("{stem}.png.part"));
    let mut narrow = if crop { Some(start(&narrow_path, h0)?) } else { None };
    let mut tiles = Vec::new();
    let mut current = None;
    let row_bytes = out_w as usize * bpp;
    for y in 0..h0 {
        let row = reader.next_row().map_err(|e| fail(&e))?.ok_or_else(|| fail(&"fewer rows than announced"))?;
        let data = &row.data()[..row_bytes];
        if let Some(w) = narrow.as_mut() {
            w.write_all(data).map_err(|e| fail(&e))?;
        }
        if tile {
            if y % tile_h == 0 {
                if let Some(done) = current.take() {
                    png::StreamWriter::finish(done).map_err(|e| fail(&e))?;
                }
                let path = dir.join(format!("{stem}-{}.png", y / tile_h + 1));
                current = Some(start(&path, tile_h.min(h0 - y))?);
                tiles.push(path.display().to_string());
            }
            if let Some(w) = current.as_mut() {
                w.write_all(data).map_err(|e| fail(&e))?;
            }
        }
    }
    if let Some(done) = current.take() {
        done.finish().map_err(|e| fail(&e))?;
    }
    if let Some(done) = narrow.take() {
        done.finish().map_err(|e| fail(&e))?;
        std::fs::rename(&narrow_path, shot).map_err(|e| fail(&e))?;
    }
    Ok(tiles)
}

fn int(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_f64).map_or(0, |f| f as i64)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Run the check. `view` and `scheme` are `None` for all.
pub fn run(store: &Store, key: &Key, view: Option<&str>, scheme: Option<&str>) -> Result<Report> {
    let cfg = store.config();
    let views: Vec<&(String, u32)> = cfg.views.iter().filter(|(n, _)| view.is_none_or(|v| v == n)).collect();
    let schemes: Vec<&(&str, u8)> = SCHEMES.iter().filter(|(n, _)| scheme.is_none_or(|s| s == *n)).collect();
    if views.is_empty() || schemes.is_empty() {
        let names: Vec<&str> = cfg.views.iter().map(|(n, _)| n.as_str()).collect();
        return Err(Error::usage(format!(
            "--view is all or one of {}; --scheme is all, light or dark",
            names.join(", ")
        )));
    }
    store.get(key)?;
    require_server(store)?;
    let chrome = find_chrome(cfg).ok_or_else(|| {
        Error::new(Code::NoBrowser, "no Chrome or Chromium found").hint("set check.chrome or ARTIFACTS_CHROME")
    })?;
    let out_dir = cfg.state.join("checks").join(key.flat());
    std::fs::create_dir_all(&out_dir).map_err(|e| Error::io(format!("cannot create {}", out_dir.display()), &e))?;
    // Pictures of a former run are removed one by one, by name. No tree is deleted here.
    for entry in std::fs::read_dir(&out_dir).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(is_result_name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let profile =
        Profile::new("artifacts-check-").map_err(|e| Error::io("cannot make a browser profile folder", &e))?;
    let chrome_run = |args: &[String]| {
        let mut cmd = browser(&chrome, profile.path(), 8000);
        cmd.args(args);
        crate::exec::run(&mut cmd, Duration::from_secs(120))
    };
    let mut results = Vec::new();
    let mut problems = Vec::new();
    for (view_name, width) in views.iter().map(|v| (&v.0, v.1)) {
        for (scheme_name, blink) in schemes.iter().map(|s| (s.0, s.1)) {
            let name = format!("{view_name}-{scheme_name}");
            let blink = format!("--blink-settings=preferredColorScheme={blink}");
            // The browser window has a 500 px floor; the frame inside it has the real width.
            let window = width.max(500);
            let dom = chrome_run(&[
                format!("--window-size={window},900"),
                blink.clone(),
                "--dump-dom".into(),
                frame_url(store, key, width, "measure", 844),
            ])
            .map_err(|e| Error::io(format!("cannot run {}", chrome.display()), &e))?;
            let Some(res) = measurement(&dom.stdout_text()) else {
                problems.push(format!("{name}: the page did not finish loading (no measurement)"));
                continue;
            };
            let full = int(&res, "height");
            let max = i64::from(cfg.limits.check_max_height);
            let height = full.clamp(400, max.max(400)) as u32;
            if full > max {
                problems.push(format!(
                    "{name}: screenshot stops at {max}px of {full}px; the rest of the page was not captured"
                ));
            }
            let shot = out_dir.join(format!("{name}.png"));
            let _ = chrome_run(&[
                format!("--window-size={window},{height}"),
                blink,
                format!("--screenshot={}", shot.display()),
                frame_url(store, key, width, "shot", height),
            ]);
            let mut tiles = Vec::new();
            if shot.is_file() {
                let tile_h = if width >= 1000 { 1400 } else { 1600 };
                match crop_and_tile(&shot, width, tile_h, &name) {
                    Ok(t) => tiles = t,
                    Err(e) => problems.push(format!("{name}: the screenshot could not be cut into tiles ({e})")),
                }
            }
            let dark = res.get("dark").and_then(Value::as_bool).unwrap_or(false);
            if dark != (scheme_name == "dark") {
                problems.push(format!("{name}: the browser did not apply the {scheme_name} scheme"));
            }
            let (scroll, inner) = (int(&res, "scrollWidth"), int(&res, "width"));
            if scroll > inner + 1 {
                problems.push(format!("{name}: the page scrolls sideways ({scroll}px wide in a {inner}px viewport)"));
            }
            problems.extend(strings(&res, "overflow").iter().map(|o| format!("{name}: sticks out: {o}")));
            let mut fonts = strings(&res, "fontsFailed");
            fonts.sort();
            fonts.dedup();
            if !fonts.is_empty() {
                problems.push(format!("{name}: fonts failed to load: {}", fonts.join(", ")));
            }
            problems
                .extend(strings(&res, "blocked").iter().map(|b| format!("{name}: blocked by the page policy: {b}")));
            results.push(View {
                view: name,
                width: inner,
                height: full,
                title: res.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                screenshot: shot.is_file().then(|| shot.display().to_string()),
                tiles,
            });
        }
    }
    problems.sort();
    problems.dedup();
    Ok(Report { url: store.url(key), dir: out_dir.display().to_string(), problems, views: results })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_names_are_the_only_files_a_run_removes() {
        for yes in ["desktop-light.png", "phone-dark.png", "desktop-light-3.png", "wide2-dark-12.png"] {
            assert!(is_result_name(yes), "{yes}");
        }
        for no in [
            "notes.txt",
            "desktop.png",
            "desktop-blue.png",
            "desktop-light-x.png",
            "a-light-1-2.png",
            "../x-light.png",
            "-light.png",
            "desktop-light.png.part",
        ] {
            assert!(!is_result_name(no), "{no}");
        }
    }

    #[test]
    fn measurement_is_read_from_the_dumped_document() {
        let dom = format!("<html><body><iframe></iframe>{MARK_OPEN}{{\"width\":390,\"title\":\"a \\u003c/script> b\"}}</script></body></html>");
        let m = measurement(&dom).unwrap();
        assert_eq!(m["width"], 390);
        assert_eq!(m["title"], "a </script> b");
        assert!(measurement("<html></html>").is_none());
        assert!(measurement(&format!("{MARK_OPEN}not json</script>")).is_none());
    }
}
