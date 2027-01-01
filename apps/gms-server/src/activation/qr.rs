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
mod tests {
    use super::render;

    // qrcode 0.15 draws one square per dark module. Decode the rendered
    // squares with rqrr 0.12 without consulting the encoder's grid.
    fn decode(svg: &str) -> String {
        let width = svg.split_once("width=\"").unwrap().1;
        let side: usize = width.split_once('"').unwrap().0.parse().unwrap();
        assert!(svg.contains(&format!("viewBox=\"0 0 {side} {side}\"")));
        let background = format!(r##"<path d="M0 0h{side}v{side}H0z" fill="#fff"/>"##);
        let (prefix, path) = svg.split_once(r##"<path fill="#000" d=""##).unwrap();
        assert!(prefix.ends_with(&background));
        let mut pixels = vec![false; side * side];
        for square in path.split_once('"').unwrap().0.split_terminator('z') {
            let origin = square
                .strip_prefix('M')
                .unwrap()
                .strip_suffix("h5v5h-5")
                .unwrap();
            let (x, y) = origin.split_once(' ').unwrap();
            let (x, y) = (x.parse::<usize>().unwrap(), y.parse::<usize>().unwrap());
            // Four white modules on every edge.
            assert!(x >= 20 && y >= 20 && x + 5 <= side - 20 && y + 5 <= side - 20);
            for row in y..y + 5 {
                pixels[row * side + x..row * side + x + 5].fill(true);
            }
        }
        let mut image =
            rqrr::PreparedImage::prepare_from_bitmap(side, side, |x, y| pixels[y * side + x]);
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1);
        grids[0].decode().unwrap().1
    }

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
