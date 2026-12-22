//! Optional, memory-only Google avatar from a previously verified OIDC profile.
//! This feature never changes scopes, app login, or calendar synchronization.

use crate::google_request::HttpMethod;
use crate::google_runner::{GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse};
use image::{ImageFormat, ImageReader};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use url::Url;

const AVATAR_HOST: &str = "lh3.googleusercontent.com";
const MAX_URL_BYTES: usize = 4096;
const MAX_IMAGE_BYTES: usize = 1_048_576;
const MAX_IMAGE_SIDE: u32 = 1024;
const MAX_DECODE_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const AVATAR_SIDE: usize = 64;

/// Strict subset of the Google photo CDN, matching the native HTTP allowlist.
/// Not Debug, so profile paths/queries cannot accidentally reach logs.
#[derive(Clone)]
pub(crate) struct VerifiedAvatarUrl(Url);

impl VerifiedAvatarUrl {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        if value.is_empty()
            || value.len() > MAX_URL_BYTES
            || value
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
            || value.contains('\\')
        {
            return None;
        }
        let authority = value.split_once("://")?.1.split(['/', '?', '#']).next()?;
        if authority.contains('@') {
            return None;
        }
        let url = Url::parse(value).ok()?;
        (url.scheme() == "https"
            && url.host_str() == Some(AVATAR_HOST)
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none_or(|port| port == 443)
            && url.fragment().is_none())
        .then_some(Self(url))
    }
}

/// A CAS flag for one optional download per REST runtime. The UI also uses
/// handle identity to discard results from any superseded/accountless session.
#[derive(Clone, Default)]
pub(crate) struct AvatarLoadTag(Arc<AtomicBool>);

impl AvatarLoadTag {
    pub(crate) fn start_once(&self) -> bool {
        !self.0.swap(true, Ordering::Relaxed)
    }

    pub(crate) fn is_same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(crate) struct AccountAvatarRequest {
    http: Arc<dyn GoogleHttpClient>,
    url: VerifiedAvatarUrl,
}

impl AccountAvatarRequest {
    pub(crate) fn new(http: Arc<dyn GoogleHttpClient>, url: VerifiedAvatarUrl) -> Self {
        Self { http, url }
    }

    pub(crate) fn load(self) -> Option<AccountAvatar> {
        let request = GoogleHttpRequest {
            operation: None,
            method: HttpMethod::Get,
            url: self.url.0.to_string(),
            headers: BTreeMap::new(),
            body: None,
            timeout: Duration::from_secs(8),
        };
        let response = self.http.send(&request, MAX_IMAGE_BYTES, None).ok()?;
        decode_response(response)
    }
}

/// Pre-sized, circular RGBA avatar; never serialized or written to disk.
pub(crate) struct AccountAvatar {
    pub(crate) rgba: Vec<u8>,
}

fn decode_response(response: GoogleHttpResponse) -> Option<AccountAvatar> {
    if response.status_code != 200
        || response.body.is_empty()
        || response.body.len() > MAX_IMAGE_BYTES
    {
        return None;
    }
    let content_type = response
        .headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case("content-type"))?
        .1
        .split(';')
        .next()?
        .trim();
    let format = if content_type.eq_ignore_ascii_case("image/png") {
        ImageFormat::Png
    } else if content_type.eq_ignore_ascii_case("image/jpeg") {
        ImageFormat::Jpeg
    } else {
        return None;
    };
    if image::guess_format(&response.body).ok()? != format {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    let mut reader = ImageReader::with_format(Cursor::new(response.body), format);
    reader.limits(limits);
    let pixels = reader.decode().ok()?;
    let crop_side = pixels.width().min(pixels.height());
    if crop_side == 0 {
        return None;
    }
    let center_crop = pixels.crop_imm(
        (pixels.width() - crop_side) / 2,
        (pixels.height() - crop_side) / 2,
        crop_side,
        crop_side,
    );
    let mut square = center_crop
        .resize_exact(
            AVATAR_SIDE as u32,
            AVATAR_SIDE as u32,
            image::imageops::FilterType::Triangle,
        )
        .into_rgba8();
    let radius = AVATAR_SIDE as f32 * 0.5;
    for (x, y, rgba) in square.enumerate_pixels_mut() {
        let x = x as f32 + 0.5 - radius;
        let y = y as f32 + 0.5 - radius;
        let coverage = (radius + 0.5 - x.hypot(y)).clamp(0.0, 1.0);
        rgba[3] = (coverage * f32::from(rgba[3])).round() as u8;
    }
    Some(AccountAvatar {
        rgba: square.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google_runner::{HttpFailure, ReadCancellation};

    #[test]
    fn accepts_the_exact_https_google_avatar_host_only() {
        assert!(
            VerifiedAvatarUrl::parse("https://lh3.googleusercontent.com/a/placeholder?s=32")
                .is_some()
        );
        for other in [
            "http://lh3.googleusercontent.com/a",
            "https://lh3.googleusercontent.com.example.invalid/a",
            "https://lh4.googleusercontent.com/a",
            "https://googleusercontent.com/a",
            "https://lh3.googleusercontent.com:442/a",
            "https://@lh3.googleusercontent.com/a",
            "https://account:secret@lh3.googleusercontent.com/a",
            "https://lh3.googleusercontent.com/a#x",
            "https://lh3.googleusercontent.com/a\n",
            "https://lh3.googleusercontent.com\\a",
        ] {
            assert!(VerifiedAvatarUrl::parse(other).is_none());
        }
    }

    fn image_bytes(format: ImageFormat, width: u32, height: u32) -> Vec<u8> {
        use image::{DynamicImage, ImageBuffer, Rgb};

        let pixels = ImageBuffer::from_pixel(width, height, Rgb([120, 40, 200]));
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(pixels)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    fn response(content_type: &str, body: Vec<u8>) -> GoogleHttpResponse {
        GoogleHttpResponse {
            status_code: 200,
            headers: BTreeMap::from([("content-type".to_owned(), content_type.to_owned())]),
            body,
        }
    }

    #[test]
    fn decoder_accepts_small_png_and_jpeg_and_masks_a_square_avatar() {
        for (format, mime) in [
            (ImageFormat::Png, "image/png"),
            (ImageFormat::Jpeg, "image/jpeg"),
        ] {
            let rgba = decode_response(response(mime, image_bytes(format, 10, 4)))
                .unwrap()
                .rgba;
            assert_eq!(rgba.len(), AVATAR_SIDE * AVATAR_SIDE * 4);
            assert_eq!(rgba[3], 0);
            let center = (AVATAR_SIDE * AVATAR_SIDE / 2 + AVATAR_SIDE / 2) * 4;
            assert_eq!(rgba[center + 3], 255);
        }
    }

    #[test]
    fn decoder_rejects_over_budget_and_spoofed_content() {
        let png = image_bytes(ImageFormat::Png, 4, 4);
        for rejected in [
            response("image/jpeg", png.clone()),
            response("text/html", png),
            response("image/png", vec![0; MAX_IMAGE_BYTES + 1]),
            response(
                "image/png",
                image_bytes(ImageFormat::Png, MAX_IMAGE_SIDE + 1, 2),
            ),
        ] {
            assert!(decode_response(rejected).is_none());
        }
    }

    struct PublicImageFixture;

    impl GoogleHttpClient for PublicImageFixture {
        fn send(
            &self,
            request: &GoogleHttpRequest,
            output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            assert_eq!(request.url, "https://lh3.googleusercontent.com/a/fixture");
            assert_eq!(request.method, HttpMethod::Get);
            assert!(request.operation.is_none());
            assert!(request.body.is_none() && request.headers.is_empty());
            assert_eq!(request.timeout, Duration::from_secs(8));
            assert_eq!(output_limit, MAX_IMAGE_BYTES);
            Ok(response("image/png", image_bytes(ImageFormat::Png, 4, 4)))
        }
    }

    #[test]
    fn avatar_download_has_no_credentials_or_product_diagnostics() {
        let url = VerifiedAvatarUrl::parse("https://lh3.googleusercontent.com/a/fixture").unwrap();
        assert!(
            AccountAvatarRequest::new(Arc::new(PublicImageFixture), url)
                .load()
                .is_some()
        );
    }

    #[test]
    fn load_tags_only_match_the_same_runtime() {
        let first = AvatarLoadTag::default();
        let other = AvatarLoadTag::default();
        assert!(first.start_once());
        assert!(!first.clone().start_once());
        assert!(first.is_same_session(&first.clone()));
        assert!(!first.is_same_session(&other));
        assert!(other.start_once());
    }
}
