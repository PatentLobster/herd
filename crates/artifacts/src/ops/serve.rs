//! `artifacts serve [--port N]`: serve the store on loopback until stopped.

use crate::error::{Code, Error, Result};
use crate::probe::{self, Probe};
use crate::serve::{Options, Server};
use crate::store::Store;
use serde_json::json;

/// Bind, print the start line or, with `--json`, one document, then serve for ever.
pub fn run(store: &Store, as_json: bool) -> Result<()> {
    let (_, root) = store.ensure_root()?;
    let cfg = store.config();
    let server = Server::bind(store, Options::from_config(cfg)).map_err(|e| {
        if e.code != Code::PortInUse {
            return e;
        }
        // Say who holds the port, when it can be told.
        match probe::ask(cfg.port) {
            Probe::Artifacts { store_id, .. } if store.store_id().is_ok_and(|id| id == store_id) => {
                Error::new(Code::PortInUse, format!("port {} is taken: this store is already being served", cfg.port))
            }
            Probe::Artifacts { .. } => Error::new(
                Code::PortInUse,
                format!("port {} is taken by an `artifacts` server for another store", cfg.port),
            )
            .hint("set serve.port or pass --port"),
            _ => Error::new(Code::PortInUse, format!("port {} is taken by another program", cfg.port))
                .hint("set serve.port or pass --port"),
        }
    })?;
    let url = server.url();
    if as_json {
        let doc = json!({"url": url, "root": root, "port": server.addr().port(), "pid": std::process::id()});
        println!("{}", json!({"schema": 1, "ok": true, "command": "serve", "result": doc, "warnings": []}));
    } else {
        println!("{} artifacts: serving {} on {url}", crate::util::now_iso(), root.display());
    }
    server.run();
    Ok(())
}
