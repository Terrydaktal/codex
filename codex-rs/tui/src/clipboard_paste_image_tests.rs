use super::*;
use pretty_assertions::assert_eq;

#[test]
fn clipboard_png_bytes_are_owned_by_the_inline_attachment() {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(/*width*/ 3, /*height*/ 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let attachment = inline_png(&png).expect("inline png");
    let encoded = attachment.strip_prefix("data:image/png;base64,").unwrap();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap(),
        png
    );
}

#[test]
fn clipboard_batch_keeps_every_image_in_order() {
    let images = [2u32, 3].map(|width| image::DynamicImage::new_rgba8(width, 1));
    let urls = encode_inline_images(images).expect("inline image batch");
    let widths = urls
        .iter()
        .map(|url| {
            let encoded = url.strip_prefix("data:image/png;base64,").unwrap();
            let png = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            image::load_from_memory(&png).unwrap().width()
        })
        .collect::<Vec<_>>();
    assert_eq!(widths, [2, 3]);
}

#[test]
fn clipboard_rejects_oversized_png_before_base64_encoding() {
    let png = vec![0; MAX_CLIPBOARD_IMAGE_DATA_URL_BYTES];

    assert!(matches!(
        inline_png(&png),
        Err(PasteImageError::EncodeFailed(error)) if error.contains("32 MiB transport limit")
    ));
}
