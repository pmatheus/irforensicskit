//! `report.html`: the collection as a page a person can read and print.
//!
//! It is built from `manifest.json` alone, so it can be written again later
//! (`irkit report <folder>`) and says nothing the manifest does not. It is
//! one file with no scripts and no links to anything outside it.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::Value;

use crate::system::human_bytes;

/// Rows shown in the long tables; the manifest has all of them.
const MAX_ROWS: usize = 500;

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn rows(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = u32::from(chunk[0]) << 16 | u32::from(*chunk.get(1).unwrap_or(&0)) << 8 | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[derive(Default)]
struct Group {
    stored: usize,
    bytes: u64,
    failed: usize,
}

/// The report for a manifest. `manifest_sha256` is the hash of the
/// `manifest.json` file the values came from.
pub fn render(m: &Value, manifest_sha256: &str) -> String {
    let host = &m["host"];
    let cancelled = m["cancelled"].as_bool().unwrap_or(false);

    // files by artifact, in the order the selection lists them
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    let mut order: Vec<&str> = Vec::new();
    let mut failures: Vec<(&str, &str, &str)> = Vec::new();
    for f in rows(&m["files"]) {
        let id = f["artifact"].as_str().unwrap_or("?");
        if !groups.contains_key(id) {
            order.push(id);
        }
        let g = groups.entry(id).or_default();
        if f["stored"].is_string() {
            g.stored += 1;
            g.bytes += f["size"].as_u64().unwrap_or(0);
        }
        if let Some(e) = f["error"].as_str() {
            g.failed += 1;
            failures.push((id, text(f, "source"), e));
        }
    }
    for l in rows(&m["live"]) {
        if let Some(e) = l["error"].as_str() {
            failures.push((l["artifact"].as_str().unwrap_or("?"), text(l, "source"), e));
        }
    }
    if let Some(e) = m["memory"]["error"].as_str() {
        failures.push(("memory", text(&m["memory"], "source"), e));
    }
    for c in rows(&m["shadow_copies"]) {
        if let Some(e) = c["error"].as_str() {
            failures.push(("shadow copy", text(c, "device"), e));
        }
        for f in rows(&c["files"]) {
            if let Some(e) = f["error"].as_str() {
                failures.push((f["artifact"].as_str().unwrap_or("?"), text(f, "source"), e));
            }
        }
    }

    let files_stored: usize = groups.values().map(|g| g.stored).sum();
    let files_bytes: u64 = groups.values().map(|g| g.bytes).sum();
    let live_count = rows(&m["live"]).count();
    let shadow_stored: u64 = rows(&m["shadow_copies"]).filter_map(|c| c["stored"].as_u64()).sum();
    let shadow_bytes: u64 = rows(&m["shadow_copies"]).filter_map(|c| c["bytes_stored"].as_u64()).sum();
    let memory_bytes = if m["memory"]["stored"].is_string() { m["memory"]["size"].as_u64().unwrap_or(0) } else { 0 };
    let total_bytes = files_bytes
        + shadow_bytes
        + memory_bytes
        + rows(&m["live"]).filter_map(|l| l["size"].as_u64()).sum::<u64>()
        + rows(&m["binaries"]).filter_map(|b| b["bytes_stored"].as_u64()).sum::<u64>();

    let mut h = String::with_capacity(64 * 1024);
    let case = esc(text(m, "case"));
    let _ = write!(
        h,
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>irkit collection report: {case}</title>
<style>
:root {{ --ink:#16202f; --soft:#5b6779; --line:#dde2ea; --bg:#f4f6fa; --card:#fff; --blue:#2f6be0; --ok:#1f8a4c; --bad:#c0392b; --warn:#b7791f; }}
* {{ box-sizing:border-box; }}
body {{ margin:0; background:var(--bg); color:var(--ink); font:14px/1.5 -apple-system,"Segoe UI",Roboto,Helvetica,Arial,sans-serif; }}
main {{ max-width:1080px; margin:0 auto; padding:28px 24px 60px; }}
header {{ display:flex; align-items:center; gap:16px; margin-bottom:22px; }}
header img {{ width:56px; height:56px; }}
h1 {{ font-size:22px; margin:0; }}
h2 {{ font-size:15px; margin:0 0 12px; }}
.sub {{ color:var(--soft); }}
section {{ background:var(--card); border:1px solid var(--line); border-radius:10px; padding:18px 20px; margin-bottom:16px; }}
.grid {{ display:grid; grid-template-columns:repeat(auto-fit,minmax(150px,1fr)); gap:12px; }}
.tile {{ border:1px solid var(--line); border-radius:8px; padding:10px 12px; }}
.tile b {{ display:block; font-size:20px; }}
.tile span {{ color:var(--soft); font-size:12px; }}
dl {{ display:grid; grid-template-columns:190px 1fr; gap:6px 16px; margin:0; }}
dt {{ color:var(--soft); }}
dd {{ margin:0; overflow-wrap:anywhere; }}
table {{ width:100%; border-collapse:collapse; font-size:13px; }}
th {{ text-align:left; color:var(--soft); font-weight:600; border-bottom:1px solid var(--line); padding:6px 8px; }}
td {{ border-bottom:1px solid var(--line); padding:6px 8px; vertical-align:top; overflow-wrap:anywhere; }}
td.n, th.n {{ text-align:right; white-space:nowrap; }}
td:first-child {{ white-space:nowrap; overflow-wrap:normal; }}
code, .mono {{ font-family:ui-monospace,SFMono-Regular,Consolas,Menlo,monospace; font-size:12px; }}
.pill {{ display:inline-block; border-radius:999px; padding:2px 10px; font-size:12px; font-weight:600; color:#fff; }}
.ok {{ background:var(--ok); }} .bad {{ background:var(--bad); }} .warn {{ background:var(--warn); }}
.bad-text {{ color:var(--bad); }}
footer {{ color:var(--soft); font-size:12px; margin-top:20px; }}
@media print {{ body {{ background:#fff; }} section {{ break-inside:avoid; }} }}
</style></head><body><main>
<header><img alt="" src="data:image/png;base64,{icon}">
<div><h1>Collection report: {case}</h1>
<div class="sub">irkit {version} &middot; {host_name} &middot; {started} to {finished}</div></div></header>
"#,
        icon = base64(include_bytes!("../../../assets/icon/irkit-112.png")),
        version = esc(text(m, "tool_version")),
        host_name = esc(text(host, "hostname")),
        started = esc(text(m, "started_utc")),
        finished = esc(text(m, "finished_utc")),
    );

    // outcome
    let status = if cancelled {
        r#"<span class="pill warn">Cancelled before the end</span>"#.to_string()
    } else if failures.is_empty() {
        r#"<span class="pill ok">Finished with no failures</span>"#.to_string()
    } else {
        format!(r#"<span class="pill bad">Finished with {} item(s) not collected</span>"#, failures.len())
    };
    let _ = write!(
        h,
        r#"<section><h2>Outcome</h2><p>{status}</p><div class="grid">
<div class="tile"><b>{}</b><span>stored in total</span></div>
<div class="tile"><b>{}</b><span>files copied</span></div>
<div class="tile"><b>{}</b><span>live-state outputs</span></div>
<div class="tile"><b>{}</b><span>memory image</span></div>
<div class="tile"><b>{}</b><span>earlier versions from shadow copies</span></div>
<div class="tile"><b>{}</b><span>items not collected</span></div>
</div></section>
"#,
        human_bytes(total_bytes),
        files_stored,
        live_count,
        if memory_bytes > 0 { human_bytes(memory_bytes) } else { "none".into() },
        shadow_stored,
        failures.len(),
    );

    // who, where, when
    let _ = write!(
        h,
        r#"<section><h2>Case and machine</h2><dl>
<dt>Case</dt><dd>{case}</dd>
<dt>Examiner</dt><dd>{examiner}</dd>
<dt>Machine</dt><dd>{hostname}</dd>
<dt>Operating system</dt><dd>{os} (kernel {kernel}, {arch})</dd>
<dt>Physical memory</dt><dd>{ram}</dd>
<dt>Run with full privileges</dt><dd>{elevated}</dd>
<dt>Started (UTC)</dt><dd>{started}</dd>
<dt>Finished (UTC)</dt><dd>{finished}</dd>
<dt>Tool</dt><dd>irkit {version}</dd>
<dt>SHA-256 of manifest.json</dt><dd class="mono">{sha}</dd>
</dl><p class="sub">Every file below is listed in <code>manifest.json</code> with its SHA-256, size and original
timestamps. Write the hash above in your notes: <code>irkit verify</code> re-reads the collection and compares
every file with the manifest, and the manifest with this hash.</p></section>
"#,
        examiner = m["examiner"].as_str().map(esc).unwrap_or_else(|| "not given".into()),
        hostname = esc(text(host, "hostname")),
        // "Windows" + "Windows Server 2025 Standard": the long form already names it
        os = if text(host, "os_version").contains(text(host, "os")) {
            esc(text(host, "os_version"))
        } else {
            esc(&format!("{} {}", text(host, "os"), text(host, "os_version")))
        },
        kernel = esc(text(host, "kernel")),
        arch = esc(text(host, "arch")),
        ram = human_bytes(host["total_memory_bytes"].as_u64().unwrap_or(0)),
        elevated = if host["elevated"].as_bool().unwrap_or(false) {
            "yes"
        } else {
            r#"<span class="bad-text">no: protected files could not be read</span>"#
        },
        started = esc(text(m, "started_utc")),
        finished = esc(text(m, "finished_utc")),
        version = esc(text(m, "tool_version")),
        sha = esc(manifest_sha256),
    );

    // memory
    if m["memory"].is_object() {
        let mem = &m["memory"];
        let _ = write!(
            h,
            r#"<section><h2>Memory image</h2><dl>
<dt>File</dt><dd class="mono">{}</dd><dt>Size</dt><dd>{} ({} bytes)</dd>
<dt>SHA-256</dt><dd class="mono">{}</dd><dt>How</dt><dd>{}</dd>{}</dl></section>
"#,
            esc(mem["stored"].as_str().unwrap_or("not written")),
            human_bytes(mem["size"].as_u64().unwrap_or(0)),
            mem["size"].as_u64().unwrap_or(0),
            esc(mem["sha256"].as_str().unwrap_or("not computed")),
            esc(mem["note"].as_str().unwrap_or(text(mem, "source"))),
            mem["error"].as_str().map(|e| format!(r#"<dt>Problem</dt><dd class="bad-text">{}</dd>"#, esc(e))).unwrap_or_default(),
        );
    } else if m["selection"]["memory"].as_bool().unwrap_or(false) {
        h.push_str(r#"<section><h2>Memory image</h2><p class="bad-text">Requested but not acquired: see "Not collected".</p></section>"#);
    }

    // files per item
    if !order.is_empty() {
        h.push_str(r#"<section><h2>Files by item</h2><table><tr><th>Item</th><th class="n">Files</th><th class="n">Size</th><th class="n">Not collected</th></tr>"#);
        for id in &order {
            let g = &groups[id];
            let _ = write!(
                h,
                r#"<tr><td class="mono">{}</td><td class="n">{}</td><td class="n">{}</td><td class="n{}">{}</td></tr>"#,
                esc(id),
                g.stored,
                human_bytes(g.bytes),
                if g.failed > 0 { " bad-text" } else { "" },
                g.failed
            );
        }
        h.push_str("</table></section>\n");
    }

    // live state
    if live_count > 0 {
        h.push_str(r#"<section><h2>Live state</h2><table><tr><th>Item</th><th>Output</th><th class="n">Size</th><th>Command and result</th></tr>"#);
        for l in rows(&m["live"]) {
            let _ = write!(
                h,
                r#"<tr><td class="mono">{}</td><td class="mono">{}</td><td class="n">{}</td><td>{}{}</td></tr>"#,
                esc(text(l, "artifact")),
                esc(l["stored"].as_str().unwrap_or("")),
                human_bytes(l["size"].as_u64().unwrap_or(0)),
                esc(l["note"].as_str().unwrap_or(text(l, "source"))),
                l["error"].as_str().map(|e| format!(r#" <span class="bad-text">{}</span>"#, esc(e))).unwrap_or_default(),
            );
        }
        h.push_str("</table></section>\n");
    }

    // shadow copies
    if rows(&m["shadow_copies"]).next().is_some() {
        h.push_str(r#"<section><h2>Volume shadow copies</h2><table><tr><th>Copy</th><th>Volume</th><th>Created (UTC)</th><th class="n">Compared</th><th class="n">Earlier versions stored</th><th class="n">Identical</th><th class="n">Size stored</th></tr>"#);
        for c in rows(&m["shadow_copies"]) {
            let _ = write!(
                h,
                r#"<tr><td class="mono">{}</td><td>{}</td><td>{}</td><td class="n">{}</td><td class="n">{}</td><td class="n">{}</td><td class="n">{}</td></tr>"#,
                esc(text(c, "device")),
                esc(text(c, "volume")),
                esc(text(c, "created_utc")),
                c["examined"].as_u64().unwrap_or(0),
                c["stored"].as_u64().unwrap_or(0),
                c["identical"].as_u64().unwrap_or(0),
                human_bytes(c["bytes_stored"].as_u64().unwrap_or(0)),
            );
        }
        h.push_str("</table></section>\n");
    }

    // executable inventory
    if rows(&m["binaries"]).next().is_some() {
        h.push_str(r#"<section><h2>Executable inventory</h2><table><tr><th>Item</th><th class="n">Executables hashed</th><th class="n">Read</th><th class="n">Not read</th><th>Lists</th></tr>"#);
        for b in rows(&m["binaries"]) {
            let lists: Vec<String> = rows(&b["outputs"]).filter_map(|o| o["stored"].as_str()).map(esc).collect();
            let _ = write!(
                h,
                r#"<tr><td class="mono">{}</td><td class="n">{}</td><td class="n">{}</td><td class="n">{}</td><td class="mono">{}</td></tr>"#,
                esc(text(b, "artifact")),
                b["executables"].as_u64().unwrap_or(0),
                human_bytes(b["bytes_read"].as_u64().unwrap_or(0)),
                b["errors"].as_u64().unwrap_or(0),
                lists.join("<br>"),
            );
        }
        h.push_str("</table></section>\n");
    }

    // failures
    h.push_str(r#"<section><h2>Not collected</h2>"#);
    if failures.is_empty() {
        h.push_str(r#"<p class="sub">Nothing: every selected item that exists on this machine was collected.</p>"#);
    } else {
        h.push_str(r#"<table><tr><th>Item</th><th>Source</th><th>Reason</th></tr>"#);
        for (id, source, reason) in failures.iter().take(MAX_ROWS) {
            let _ = write!(
                h,
                r#"<tr><td class="mono">{}</td><td class="mono">{}</td><td>{}</td></tr>"#,
                esc(id),
                esc(source),
                esc(reason)
            );
        }
        h.push_str("</table>");
        if failures.len() > MAX_ROWS {
            let _ = write!(h, r#"<p class="sub">{} more in manifest.json.</p>"#, failures.len() - MAX_ROWS);
        }
    }
    h.push_str("</section>\n");

    // selection
    let ids: Vec<String> = rows(&m["selection"]["artifacts"]).filter_map(Value::as_str).map(esc).collect();
    let _ = write!(
        h,
        r#"<section><h2>What was selected</h2><p class="mono">{}</p><p class="sub">Memory: {}.</p></section>
<footer>Generated by irkit {} from manifest.json. This page is a summary; the manifest is the record.</footer>
</main></body></html>
"#,
        ids.join(", "),
        if m["selection"]["memory"].as_bool().unwrap_or(false) { "requested" } else { "not requested" },
        esc(text(m, "tool_version")),
    );
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet_and_padding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn the_report_names_failures_and_escapes_what_came_from_the_machine() {
        let m = serde_json::json!({
            "tool_version": "0.0.0", "case": "<b>CASE</b>", "examiner": null, "cancelled": false,
            "started_utc": "2026-01-01T00:00:00Z", "finished_utc": "2026-01-01T00:01:00Z",
            "host": { "hostname": "pc<1>", "os": "Windows", "os_version": "11", "kernel": "26100", "arch": "x86_64",
                      "total_memory_bytes": 8589934592u64, "elevated": false },
            "selection": { "artifacts": ["win.evtx"], "memory": false },
            "memory": null, "live": [],
            "files": [
                { "artifact": "win.evtx", "source": "C:\\a.evtx", "stored": "files/C/a.evtx", "size": 1024, "sha256": "ab" },
                { "artifact": "win.evtx", "source": "C:\\<locked>.evtx", "stored": null, "size": 0, "error": "access denied" }
            ]
        });
        let html = render(&m, "deadbeef");
        assert!(html.contains("&lt;b&gt;CASE&lt;/b&gt;") && !html.contains("<b>CASE</b>"));
        assert!(html.contains("pc&lt;1&gt;"));
        assert!(html.contains("Finished with 1 item(s) not collected"));
        assert!(html.contains("C:\\&lt;locked&gt;.evtx") && html.contains("access denied"));
        assert!(html.contains("deadbeef"));
        assert!(html.contains("protected files could not be read"));
    }
}
