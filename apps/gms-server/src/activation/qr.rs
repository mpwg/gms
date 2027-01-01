// SPDX-License-Identifier: AGPL-3.0-or-later

//! Inline activation code for #45. Only the encoded image belongs in HTML.

use qrcode::{QrCode, render::svg};

pub(super) fn render(url: &str) -> Option<String> {
    let mut image = QrCode::new(url)
        .ok()?
        .render::<svg::Color>()
        .quiet_zone(true)
        .module_dimensions(5, 5)
        .light_color(svg::Color("#fff"))
        .dark_color(svg::Color("#000"))
        .build();
    // Drop the XML declaration before embedding the SVG in HTML.
    image.drain(..image.find("<svg ")?);
    Some(image)
}

#[cfg(test)]
#[path = "../../tests/support/qr.rs"]
mod decoder;

#[cfg(test)]
mod tests {
    use super::{decoder::decode, render};

    #[test]
    fn activation_url_survives_the_inline_svg_without_literal_credentials() {
        let token = "0123456789abcdef".repeat(4);
        let url = format!("https://gms.example.test:8443/activate/{token}");
        let svg = render(&url).expect("missing activation QR");
        assert!(svg.starts_with("<svg "));
        assert!(svg.trim_end().ends_with("</svg>"));
        assert!(!svg.contains(&token));
        assert!(!svg.contains("gms.example.test"));
        assert!(!svg.contains("href="));
        assert!(!svg.contains("<script"));
        assert!(!svg.contains("url("));
        assert_eq!(decode(&svg), url);
    }

    #[test]
    fn an_oversized_url_is_rejected_without_truncation() {
        let url = format!("https://gms.example.test/activate/{}", "a".repeat(100_000));
        assert!(render(&url).is_none());
    }
}
