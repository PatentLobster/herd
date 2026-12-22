//! Server-sent events framing of `GET /api/events` (wire.md section 11). Open until api 1.

/// The comment line sent every 15 s to keep the stream open.
pub const SSE_KEEPALIVE: &str = ": keepalive\n\n";

fn data_lines(out: &mut String, data: &str) {
    // Compact JSON never holds a raw newline; split anyway so a stray one cannot end the
    // event early (each line becomes its own `data:` line, as the SSE format joins them).
    for line in data.split('\n') {
        out.push_str("data: ");
        out.push_str(line.strip_suffix('\r').unwrap_or(line));
        out.push('\n');
    }
}

/// One event: `id: <cursor>`, `event: <kind>`, `data: <event JSON>`, then a blank line.
pub fn sse_event(cursor: &str, kind: &str, data_json: &str) -> String {
    let mut out = String::with_capacity(cursor.len() + kind.len() + data_json.len() + 24);
    out.push_str("id: ");
    out.push_str(cursor);
    out.push_str("\nevent: ");
    out.push_str(kind);
    out.push('\n');
    data_lines(&mut out, data_json);
    out.push('\n');
    out
}

/// The gap frame: `event: gap` with the error object as data; the stream then ends.
pub fn sse_gap(error_json: &str) -> String {
    let mut out = String::from("event: gap\n");
    data_lines(&mut out, error_json);
    out.push('\n');
    out
}
