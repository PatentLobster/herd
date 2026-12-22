//! What the server does to an HTML page: the skeleton for a page without a
//! doctype, the splice before `</body>`, and the three fixed snippets (reload, measure, the
//! frame page of `check`). Bytes are spliced; a page is never decoded and encoded again.

use crate::store::Key;

/// v1's skeleton, byte for byte. A published-page contract of one harness tells authors
/// to leave the doctype out; without this such a page would be shown in quirks mode.
pub const SKELETON_OPEN: &str = concat!(
    "<!doctype html><html><head><meta charset=\"utf-8\">",
    "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">",
    "<style>:root{color-scheme:light;box-sizing:border-box;padding-top:env(safe-area-inset-top,0px);",
    "padding-bottom:env(safe-area-inset-bottom,0px)}html{scroll-padding-top:env(safe-area-inset-top,0px)}",
    "body{margin:0;padding:0;font:14px -apple-system,BlinkMacSystemFont,sans-serif;background:#fff;color:#000}",
    "img{max-width:100%}[hidden]:not([hidden=until-found i]){display:none!important}</style></head><body>"
);
pub const SKELETON_CLOSE: &str = "</body></html>";

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn starts_with_nocase(data: &[u8], prefix: &[u8]) -> bool {
    data.len() >= prefix.len() && data[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|w| w == needle)
}

/// Offset of the first byte after a byte-order mark, white space and comments, looking at the
/// first 4096 bytes only (as v1 did). `None` when a comment does not end there.
fn after_preamble(data: &[u8]) -> Option<usize> {
    let end = data.len().min(4096);
    let mut i = 0;
    while data[i..end].starts_with(&[0xef, 0xbb, 0xbf]) {
        i += 3;
    }
    loop {
        while i < end && is_space(data[i]) {
            i += 1;
        }
        if data[i..end].starts_with(b"<!--") {
            i += 4 + find(&data[i + 4..end], b"-->")? + 3;
        } else {
            return Some(i);
        }
    }
}

/// Whether the page starts with a doctype or `<html`.
pub fn has_doctype(data: &[u8]) -> bool {
    let end = data.len().min(4096);
    after_preamble(data)
        .is_some_and(|i| starts_with_nocase(&data[i..end], b"<!doctype") || starts_with_nocase(&data[i..end], b"<html"))
}

/// The page as it is when it has a doctype; inside the skeleton otherwise.
pub fn with_skeleton(data: Vec<u8>) -> Vec<u8> {
    if has_doctype(&data) {
        return data;
    }
    let mut out = Vec::with_capacity(data.len() + SKELETON_OPEN.len() + SKELETON_CLOSE.len());
    out.extend_from_slice(SKELETON_OPEN.as_bytes());
    out.extend_from_slice(&data);
    out.extend_from_slice(SKELETON_CLOSE.as_bytes());
    out
}

fn insert(mut data: Vec<u8>, at: usize, snippet: &[u8]) -> Vec<u8> {
    data.splice(at..at, snippet.iter().copied());
    data
}

/// Put `snippet` before the last `</body>`, or at the end.
pub fn splice_before_body_end(data: Vec<u8>, snippet: &[u8]) -> Vec<u8> {
    let tag = b"</body>";
    let at = (0..=data.len().saturating_sub(tag.len()))
        .rev()
        .find(|&i| data.len() >= tag.len() && data[i..i + tag.len()].eq_ignore_ascii_case(tag))
        .unwrap_or(data.len());
    insert(data, at, snippet)
}

/// Put `snippet` as early as a script may stand: after the opening `<head>` tag, else after
/// `<html …>`, else after the doctype, else before `</body>`. The measuring script goes here so
/// that it hears about requests the page policy blocks while the page is still loading.
pub fn splice_early(data: Vec<u8>, snippet: &[u8]) -> Vec<u8> {
    let window = data.len().min(65_536);
    let start = after_preamble(&data).unwrap_or(0).min(window);
    let tag_end = |name: &[u8]| {
        let mut from = start;
        while let Some(i) = data[from..window].windows(name.len()).position(|w| w.eq_ignore_ascii_case(name)) {
            let at = from + i;
            let next = data.get(at + name.len()).copied();
            if next.is_some_and(|b| b == b'>' || b == b'/' || is_space(b)) {
                return data[at..window].iter().position(|b| *b == b'>').map(|j| at + j + 1);
            }
            from = at + name.len();
        }
        None
    };
    match tag_end(b"<head").or_else(|| tag_end(b"<html")).or_else(|| tag_end(b"<!doctype")) {
        Some(at) => insert(data, at, snippet),
        None => splice_before_body_end(data, snippet),
    }
}

/// The script a normal view gets. It asks for the wait route as a picture: a sandboxed
/// page cannot open an event stream or `fetch` its own server, but it can load an image. The
/// picture loads when the folder changed; no picture after a long wait means "ask again", and a
/// quick failure (the server is busy or gone) backs off up to 30 s.
pub fn reload_script(key: &Key, token: &str) -> String {
    format!(
        "<script>(function(){{var u='/_/wait/{}/{}?sig={}',d=1000;function go(){{var t=Date.now(),i=new Image();\
         i.onload=function(){{location.reload()}};\
         i.onerror=function(){{if(Date.now()-t>5000){{d=1000;go()}}else{{setTimeout(go,d);d=Math.min(d*2,30000)}}}};\
         i.src=u+'&r='+t}}go()}})();</script>",
        key.category, key.slug, token
    )
}

/// Added for `?check=measure` only. v1's measurements, plus the requests the page policy
/// blocked. The result goes into a JSON script tag, as in v1, and to the frame page by
/// `postMessage`, because a sandboxed page is another origin and cannot be read from outside.
pub const MEASURE_JS: &str = r#"<script>(function(){
var blocked=[];document.addEventListener('securitypolicyviolation',function(e){
  var b=(e.violatedDirective||'')+' '+(e.blockedURI||'');if(blocked.length<20&&blocked.indexOf(b)<0)blocked.push(b)});
function desc(el){var s=el.tagName.toLowerCase();if(el.id)s+='#'+el.id;if(el.classList.length)s+='.'+[].slice.call(el.classList,0,2).join('.');
  var t=(el.textContent||'').trim().replace(/\s+/g,' ').slice(0,40);return t?s+' "'+t+'"':s}
function clipped(el){for(var p=el.parentElement;p&&p!==document.body;p=p.parentElement){var o=getComputedStyle(p).overflowX;
  if(o==='auto'||o==='scroll'||o==='hidden'||o==='clip')return true}return false}
function run(){var d=document.documentElement,cw=d.clientWidth,out=[],all=document.body.getElementsByTagName('*');
  for(var i=0;i<all.length&&out.length<12;i++){var el=all[i],r=el.getBoundingClientRect();
    if(!r.width||r.right<=cw+1||clipped(el))continue;var pr=el.parentElement&&el.parentElement.getBoundingClientRect();
    if(pr&&pr.right>cw+1&&el.parentElement!==document.body)continue;out.push(desc(el)+' (right edge '+Math.round(r.right)+'px)')}
  var failed=[];if(document.fonts)document.fonts.forEach(function(f){if(f.status==='error')failed.push(f.family)});
  var res={width:cw,scrollWidth:d.scrollWidth,height:Math.max(d.scrollHeight,document.body.scrollHeight),
    dark:matchMedia('(prefers-color-scheme: dark)').matches,overflow:out,fontsFailed:failed,title:document.title,blocked:blocked};
  var s=document.createElement('script');s.type='application/json';s.id='__artifacts_measure';
  s.textContent=JSON.stringify(res).replace(/</g,'\\u003c');document.body.appendChild(s);
  try{if(parent!==window)parent.postMessage({__artifacts_measure:res},'*')}catch(e){}}
function go(){(document.fonts&&document.fonts.ready?document.fonts.ready:Promise.resolve()).then(function(){setTimeout(run,100)})}
if(document.readyState==='complete')go();else addEventListener('load',go)})();</script>"#;

/// The one script of the frame page. It reads `src`, `w`, `h` and `mode` from its own
/// address, accepts only a path under `/a/` and digits, and copies the measurement the framed
/// page sends into its own document, where `--dump-dom` prints it.
///
/// A sandboxed frame lives in another process, and the browser's virtual-time budget does not
/// wait for it (measured: the document was dumped before the frame had loaded). So the frame
/// page keeps one short request to `/_/check/tick` pending, again and again, which pauses
/// virtual time in real time: until the measurement arrived, or, for a screenshot, until the
/// frame has loaded and a few more ticks have passed. Between two ticks it lets 50 ms of
/// virtual time pass, which is what moves the framed page's own timers. At most 100 ticks.
pub const FRAME_JS: &str = r#"(function(){var q=new URLSearchParams(location.search),src=q.get('src')||'',w=q.get('w')||'390',h=q.get('h')||'844',mode=q.get('mode')||'measure';
if(!/^\/a\/[A-Za-z0-9_.~%\/-]+$/.test(src)||/(^|\/)\.\.?(\/|$)/.test(src)||src.indexOf('//')>=0||!/^[0-9]{1,5}$/.test(w)||!/^[0-9]{1,5}$/.test(h)||(mode!=='measure'&&mode!=='shot'))return;
var f=document.createElement('iframe'),n=0,loaded=false,after=0,done=false;f.id='f';f.style.width=w+'px';f.style.height=h+'px';
f.addEventListener('load',function(){loaded=true});
addEventListener('message',function(e){if(e.source!==f.contentWindow||!e.data||!e.data.__artifacts_measure||done)return;done=true;
var s=document.createElement('script');s.type='application/json';s.id='__artifacts_measure';
s.textContent=JSON.stringify(e.data.__artifacts_measure).replace(/</g,'\\u003c');document.body.appendChild(s)});
function tick(){if(done||n++>=100||(mode==='shot'&&loaded&&after++>=3))return;var i=new Image();i.onload=i.onerror=function(){setTimeout(tick,50)};i.src='/_/check/tick?n='+n}
f.src=src+'?check='+mode;document.body.appendChild(f);tick()})();"#;

/// The frame page: fixed bytes. Nothing from the request is written into it.
pub fn frame_page() -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>artifacts check frame</title>\
         <style>html,body{{margin:0;background:#7f7f7f}}iframe{{border:0;display:block}}</style></head>\
         <body><script>{FRAME_JS}</script></body></html>"
    )
}

/// `sha256-…` source of the frame page's script, for its `script-src`.
pub fn frame_script_hash() -> String {
    crate::util::base64(&crate::util::sha256(FRAME_JS.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_doctype_test_matches_v1() {
        // v1: re.match(rb'(?is)(<!--.*?-->\s*)*(<!doctype|<html)', data[:4096].lstrip(BOM).lstrip())
        for yes in [
            &b"<!doctype html><p>x"[..],
            b"<!DOCTYPE html>",
            b"<html lang=en>",
            b"\xef\xbb\xbf  \n<!doctype html>",
            b"<!-- a --><!-- b -->\n<HTML>",
            b"\n\t <!-- <p> --> <!doctype html>",
        ] {
            assert!(has_doctype(yes), "{:?}", String::from_utf8_lossy(yes));
        }
        for no in [
            &b"<p>hello</p>"[..],
            b"",
            b"<style>a{}</style><div>",
            b"<!-- never closed <!doctype html>",
            b"<!-- a --> text <!doctype html>",
            b"x<!doctype html>",
        ] {
            assert!(!has_doctype(no), "{:?}", String::from_utf8_lossy(no));
        }
        let mut late = vec![b' '; 5000];
        late.extend_from_slice(b"<!doctype html>");
        assert!(!has_doctype(&late), "only the first 4096 bytes are looked at");
    }

    #[test]
    fn p1_skeleton_bytes_are_v1s() {
        let out = with_skeleton(b"<h1>x</h1>".to_vec());
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, format!("{SKELETON_OPEN}<h1>x</h1>{SKELETON_CLOSE}"));
        assert!(SKELETON_OPEN.starts_with("<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\""));
        // Length and SHA-256 of v1's SKELETON_OPEN and SKELETON_CLOSE, taken from the v1 source text.
        assert_eq!(SKELETON_OPEN.len(), 535);
        let sha = |s: &str| crate::util::hex(&crate::util::sha256(s.as_bytes()));
        assert_eq!(sha(SKELETON_OPEN), "1d46a31247c02fbf5a57485373f5d096d0d3054525aac46566e771eeaf50ab87");
        assert_eq!(sha(SKELETON_CLOSE), "534eea26e25b4b30614a9fc9251edab2bf9f7d43fb984ad7934a9cdf90e59d57");
        let kept = b"<!doctype html><p>".to_vec();
        assert_eq!(with_skeleton(kept.clone()), kept);
    }

    #[test]
    fn p2_splice_goes_before_the_last_body_end_and_keeps_other_bytes() {
        let page = b"<body>a</body><!-- </BODY> -->\xff\xfe".to_vec();
        let out = splice_before_body_end(page, b"[S]");
        assert_eq!(out, b"<body>a</body><!-- [S]</BODY> -->\xff\xfe");
        assert_eq!(splice_before_body_end(b"no end tag \xff".to_vec(), b"[S]"), b"no end tag \xff[S]");
        assert_eq!(splice_before_body_end(Vec::new(), b"[S]"), b"[S]");
    }

    #[test]
    fn measure_script_goes_right_after_head() {
        let out = splice_early(b"<!doctype html><html><header></header><HEAD lang=x><title>".to_vec(), b"[S]");
        assert_eq!(out, b"<!doctype html><html><header></header><HEAD lang=x>[S]<title>");
        assert_eq!(splice_early(b"<!doctype html><p>x".to_vec(), b"[S]"), b"<!doctype html>[S]<p>x");
        assert_eq!(splice_early(b"<p>x</body>".to_vec(), b"[S]"), b"<p>x[S]</body>");
        let wrapped = splice_early(with_skeleton(b"<p>x".to_vec()), b"[S]");
        assert!(wrapped.starts_with(b"<!doctype html><html><head>[S]<meta charset"));
    }

    #[test]
    fn reload_script_names_only_its_own_wait_route() {
        let key = Key::new("reviews", "widget-review").unwrap();
        let s = reload_script(&key, "abc-3-99");
        assert!(s.contains("'/_/wait/reviews/widget-review?sig=abc-3-99'"));
        assert!(s.starts_with("<script>") && s.ends_with("</script>"));
        assert!(!s.contains("EventSource") && !s.contains("fetch("));
    }
}
