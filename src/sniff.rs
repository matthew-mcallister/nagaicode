//! MIME and text encoding sniffing. Based on the WHATWG MIME sniffing
//! standard, with most file magic tests done by the `infer` crate.

use encoding_rs::Encoding;
use mime::Mime;

const RESOURCE_HEADER_LEN: usize = 1445;

fn resource_header(content: &[u8]) -> &[u8] {
    &content[..RESOURCE_HEADER_LEN.min(content.len())]
}

pub(crate) fn mime_is_html(mime: &Mime) -> bool {
    let essence = mime.essence_str();
    essence == "text/html" || essence == "application/xhtml+xml"
}

pub(crate) fn mime_is_text(mime: &Mime) -> bool {
    mime.type_() == "text"
        || mime.suffix().map_or(false, |x| x == "json" || x == "xml")
        || (
            mime.type_() == "application"
            && ["json", "xml", "javascript", "x-javascript", "toml", "yaml", "x-yaml"].iter()
                .any(|&s| mime.subtype() == s)
        )
}

pub(crate) fn mime_is_unknown(mime: &Mime) -> bool {
    let essence = mime.essence_str();
    essence == "unknown/unknown"
        || essence == "application/unknown"
        || essence == "*/*"
}

fn is_binary_byte(b: u8) -> bool {
    b < 0x09 || b == 0x0b || (b > 0x0D && b < 0x20 && b != 0x1B)
}

fn is_plain_text(content: &[u8]) -> bool {
    const BOM: &'static [&'static [u8]] = &[b"\xEF\xBB\xBF", b"\xFE\xFF", b"\xFF\xFE"];
    if BOM.iter().any(|bom| content.starts_with(bom)) { return true; }
    !resource_header(content).iter().any(|&b| is_binary_byte(b))
}

/// Attempts to sniff MIME type from content.
fn sniff_mime(content: &[u8]) -> Option<Mime> {
    if let Some(ty) = infer::get(content) {
        return Some(ty.mime_type().parse().unwrap());
    }

    if is_plain_text(content) {
        return Some(mime::TEXT_PLAIN);
    }

    None
}

/// Guess the MIME type of a document by combining its declared type (if
/// any) with the type determined by sniffing its contents.
pub(crate) fn guess_mime(content_type: Option<&str>, content: &[u8]) -> Option<Mime> {
    let declared: Option<Mime> = content_type.and_then(|c| c.parse::<Mime>().ok())
        // Pretend we never saw these
        .filter(|mime| !mime_is_unknown(mime));
    let Some(declared) = declared else { return sniff_mime(content) };

    if declared.type_() == "image" {
        let sniffed = sniff_mime(content);
        // If both declared and sniffed are images, rely on sniffed type
        // in case server declares wrong image type
        if let Some(sniffed) = sniffed && sniffed.type_() == "image" {
            return Some(sniffed);
        } else {
            return Some(declared);
        }
    }

    // The standard also specifies a rule for detecting binary
    // mislabeled as text/plain, but this is based on an Apache bug
    // fixed 20 years ago so we skip it

    Some(declared)
}

/// Extracts the encoding from the 'charset' attribute of a MIME type.
fn encoding_from_mime(mime: &Mime) -> Option<&'static Encoding> {
    let charset = mime.get_param("charset")?.as_str().as_bytes();
    Encoding::for_label(charset)
}

fn looks_like_utf8(content: &[u8]) -> bool {
    let mut end = content.len().min(RESOURCE_HEADER_LEN);
    while end < content.len().min(RESOURCE_HEADER_LEN + 3)
        && content[end] & 0xc0 == 0xc0
    {
        end += 1;
    }
    std::str::from_utf8(&content[..end]).is_ok()
}

/// Makes a best guess at text encoding from content.
fn sniff_encoding(content: &[u8]) -> Option<&'static Encoding> {
    if content.starts_with(b"\xEF\xBB\xBF") {
        Some(encoding_rs::UTF_8)
    } else if content.starts_with(b"\xFE\xFF") {
        Some(encoding_rs::UTF_16BE)
    } else if content.starts_with(b"\xFF\xFE") {
        Some(encoding_rs::UTF_16LE)
    } else if looks_like_utf8(content) {
        Some(encoding_rs::UTF_8)
    } else {
        // TODO: Implement or find a library for HTML charset scan, UTF16 w/o
        // BOM, and non-Unicode encodings
        None
    }
}

/// Makes a best guess at the encoding of a text file.
pub(crate) fn guess_encoding(content_type: Option<&str>, content: &[u8]) -> &'static Encoding {
    let mime = content_type.and_then(|c| c.parse::<Mime>().ok());
    mime.as_ref()
        .and_then(encoding_from_mime)
        .or_else(|| sniff_encoding(content))
        .unwrap_or(encoding_rs::UTF_8)
}
