//! `artifacts check DIR [--view V] [--scheme S]`. Exit 0 when it ran, problems or not.

use crate::error::Result;
use crate::output::Outcome;
use crate::store::Store;
use serde_json::json;

pub fn run(store: &Store, dir: &str, view: Option<&str>, scheme: Option<&str>) -> Result<Outcome> {
    let key = store.resolve(dir)?;
    let all = |v: Option<&str>| v.filter(|v| *v != "all").map(str::to_string);
    let report = crate::check::run(store, &key, all(view).as_deref(), all(scheme).as_deref())?;
    let views: Vec<_> = report
        .views
        .iter()
        .map(|v| {
            json!({"view": v.view, "width": v.width, "height": v.height, "title": v.title,
                   "screenshot": v.screenshot, "tiles": v.tiles})
        })
        .collect();
    // v1's keys, printed with indent 2 as v1 did.
    let result = json!({"url": report.url, "dir": report.dir, "problems": report.problems, "views": views});
    Ok(Outcome { plain: serde_json::to_string_pretty(&result).unwrap_or_default(), result, warnings: Vec::new() })
}
