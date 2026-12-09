//! The address for a phone as a QR code.
use qrcodegen::{QrCode, QrCodeEcc};

/// `text` as an SVG QR code: black on white, with the four-module border scanners want.
pub fn svg(text: &str) -> Option<String> {
    let qr = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let (n, quiet) = (qr.size(), 4);
    let path: String = (0..n)
        .flat_map(|y| (0..n).map(move |x| (x, y)))
        .filter(|&(x, y)| qr.get_module(x, y))
        .map(|(x, y)| format!("M{},{}h1v1h-1z", x + quiet, y + quiet))
        .collect();
    let s = n + 2 * quiet;
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {s} {s}" shape-rendering="crispEdges"><rect width="{s}" height="{s}" fill="#fff"/><path d="{path}" fill="#000"/></svg>"##
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_address() {
        let svg = super::svg("http://192.168.0.10:8085/?token=abcd2345").unwrap();
        // Version 3 at medium correction: 29 modules, 37 with the border.
        assert!(svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 37 37""#), "{svg}");
        // A finder pattern's corner, inside the border.
        assert!(svg.contains("M4,4h1v1h-1z"));
    }
}
