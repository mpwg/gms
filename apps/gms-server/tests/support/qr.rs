// SPDX-License-Identifier: AGPL-3.0-or-later

// qrcode 0.15 draws one square per dark module. Decode the rendered
// squares with rqrr 0.12 without consulting the encoder's grid.
pub fn decode(svg: &str) -> String {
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
