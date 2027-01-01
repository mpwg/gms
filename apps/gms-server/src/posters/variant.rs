// SPDX-License-Identifier: AGPL-3.0-or-later

//! Image size and output format requested by Jellyfin clients.

use axum::{
    http::{StatusCode, Uri},
    response::Result as HttpResult,
};
use gms_store::{
    artwork::Image,
    posters::{self, Format},
};
use image::ImageFormat;
use tokio::sync::Semaphore;

use super::{ImagePath, check_index, integer, invalid, render};

// Take a permit before reading image bytes. Cancellation must leave the
// permit with the CPU task until decoding and encoding actually finish.
pub(super) static RENDERS: Semaphore = Semaphore::const_new(2);

#[derive(Default, Debug, PartialEq)]
pub(super) struct Variant {
    width: Option<u32>,
    height: Option<u32>,
    max_width: Option<u32>,
    max_height: Option<u32>,
    quality: Option<u8>,
    format: Option<ImageFormat>,
}

fn dimension(field: &str, value: &str) -> HttpResult<u32> {
    let n = integer(field, value)?;
    if n <= 0 {
        return Err(invalid(field, value).into());
    }
    Ok(n.cast_unsigned())
}

fn format(value: &str) -> Option<ImageFormat> {
    match value.to_ascii_lowercase().as_str() {
        "jpg" => Some(ImageFormat::Jpeg),
        "png" => Some(ImageFormat::Png),
        "webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

impl Variant {
    pub(super) fn parse(path: &ImagePath, uri: &Uri) -> HttpResult<Self> {
        let mut result = Self::default();
        for (name, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        {
            result.apply(&name, &value)?;
        }
        for (name, value) in &path.options {
            if name == "format" && format(value).is_none() {
                return Err(invalid(name, value).into());
            }
            result.apply(name, value)?;
        }
        Ok(result)
    }

    fn apply(&mut self, field: &str, value: &str) -> HttpResult<()> {
        match field.to_ascii_lowercase().as_str() {
            "imageindex" => check_index(value)?,
            "width" => self.width = Some(dimension("width", value)?),
            "height" => self.height = Some(dimension("height", value)?),
            "maxwidth" => self.max_width = Some(dimension("maxWidth", value)?),
            "maxheight" => self.max_height = Some(dimension("maxHeight", value)?),
            "format" => self.format = format(value),
            "quality" => {
                let quality = integer("quality", value)?;
                self.quality = Some(quality.clamp(1, 100) as u8);
            }
            "percentplayed" => {
                if !value.parse::<f64>().is_ok_and(f64::is_finite) {
                    return Err(invalid("percentPlayed", value).into());
                }
            }
            "unplayedcount" | "blur" | "fillwidth" | "fillheight" => {
                integer(field, value)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn original(&self) -> bool {
        self == &Self::default()
    }

    // One explicit dimension preserves the source aspect ratio. Two
    // dimensions select a new ratio. Fit it inside both the requested
    // bounds and the original frame, rounding half pixels to even.
    fn size(&self, source: (u32, u32)) -> (u32, u32) {
        let (w, h) = source;
        let (width, height) = match (self.width, self.height) {
            (Some(x), Some(y)) => (f64::from(x), f64::from(y)),
            (Some(x), None) => (f64::from(x), f64::from(x) * f64::from(h) / f64::from(w)),
            (None, Some(y)) => (f64::from(y) * f64::from(w) / f64::from(h), f64::from(y)),
            (None, None) => (f64::from(w), f64::from(h)),
        };
        let scale = 1.0_f64
            .min(f64::from(self.max_width.unwrap_or(w).min(w)) / width)
            .min(f64::from(self.max_height.unwrap_or(h).min(h)) / height);
        match (
            (width * scale).round_ties_even() as u32,
            (height * scale).round_ties_even() as u32,
        ) {
            (0, _) | (_, 0) => source,
            size => size,
        }
    }

    pub(super) fn render(self, image: Image) -> Result<Output, StatusCode> {
        let bytes = image.data.ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        let original = posters::dimensions(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
        let size = self.size(original);
        let source = image_format(image.format);
        let target = self.format.unwrap_or(source);
        let body = if size == original && target == source && self.quality.is_none() {
            bytes
        } else {
            render::encode(&bytes, source, target, size, self.quality)?
        };
        Ok(Output {
            format: target,
            length: body.len(),
            body,
        })
    }
}

fn image_format(format: Format) -> ImageFormat {
    match format {
        Format::Png => ImageFormat::Png,
        Format::Jpeg => ImageFormat::Jpeg,
    }
}

pub(super) struct Output {
    pub(super) format: ImageFormat,
    pub(super) length: usize,
    pub(super) body: Vec<u8>,
}

impl Output {
    pub(super) fn original(image: Image) -> Self {
        Self {
            format: image_format(image.format),
            length: image.length.cast_unsigned() as usize,
            body: image.data.unwrap_or_default(),
        }
    }
}
