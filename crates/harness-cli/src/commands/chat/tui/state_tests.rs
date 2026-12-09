use super::*;

#[test]
fn text_selection_bounds_order_a_backwards_drag() {
    let forward = TextSelection {
        anchor: (2, 3),
        cursor: (4, 1),
        dragging: true,
    };
    let backwards = TextSelection {
        anchor: (4, 1),
        cursor: (2, 3),
        dragging: true,
    };
    assert_eq!(forward.bounds(), ((2, 3), (4, 1)));
    assert_eq!(backwards.bounds(), ((2, 3), (4, 1)));
    assert!(forward.is_range());
    assert!(!TextSelection {
        anchor: (2, 3),
        cursor: (2, 3),
        dragging: true,
    }
    .is_range());
}

#[test]
fn attach_image_inserts_marker_and_submits_data_url() {
    let mut c = ComposerState::default();
    c.insert_str("check");
    c.attach_image(293, 400, "data:image/png;base64,AAA".to_string());
    assert_eq!(c.text, "check [Image 1] ");
    assert_eq!(c.image_count(), 1);

    c.insert_str("please");
    let sub = c.take_for_submit();
    assert_eq!(sub.display_text, "check [Image 1] please");
    assert_eq!(sub.expanded_text, "check [Image 1] please");
    assert_eq!(sub.image_data_urls, vec!["data:image/png;base64,AAA"]);
    assert!(c.text.is_empty());
    assert_eq!(c.image_count(), 0);
}

fn png_data_url(width: u32, height: u32) -> String {
    use base64::Engine;

    let image = image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([(x * 9) as u8, (y * 17) as u8, 120, 255])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .expect("encode png");
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
    )
}

#[test]
fn attached_image_decodes_into_a_half_block_preview() {
    let mut c = ComposerState::default();
    c.attach_image(32, 18, png_data_url(32, 18));

    let preview = c.attachments[0].preview.as_ref().expect("preview");
    assert!(preview.width > 0 && preview.width <= PREVIEW_MAX_COLS as u16);
    assert!(preview.height > 0 && preview.height <= PREVIEW_MAX_ROWS as u16);
    assert_eq!(
        preview.cells.len(),
        preview.width as usize * preview.height as usize
    );
    assert!(preview.cell(0, 0).is_some());
    assert!(preview.cell(preview.width, 0).is_none());
}

#[test]
fn a_narrow_composer_downsamples_the_preview_instead_of_cropping_it() {
    let mut c = ComposerState::default();
    c.attach_image(32, 18, png_data_url(32, 18));
    let preview = c.attachments[0].preview.clone().expect("preview");
    let (dest_w, dest_h) = (preview.width / 2, preview.height / 2);

    let sampled = preview
        .sampled_cell(dest_w - 1, dest_h - 1, dest_w, dest_h)
        .expect("sampled cell");
    // The last destination cell must come from the bottom-right of the image, not fall off
    // the end of the source grid.
    assert!(matches!(sampled.0, ratatui::style::Color::Rgb(..)));
    assert!(preview.sampled_cell(dest_w, 0, dest_w, dest_h).is_none());
}

#[test]
fn an_unreadable_image_data_url_still_attaches_as_a_token() {
    let mut c = ComposerState::default();
    c.attach_image(293, 400, "data:image/png;base64,AAA".to_string());

    assert_eq!(c.text, "[Image 1] ");
    assert!(c.attachments[0].preview.is_none());
}

#[test]
fn remove_attachment_drops_the_token_preview_and_extra_space() {
    let mut c = ComposerState::default();
    c.insert_str("before ");
    c.attach_image(8, 8, png_data_url(8, 8));
    c.insert_str("after");
    let token = c.attachments[0].token.clone();

    c.remove_attachment(&token);

    assert_eq!(c.text, "before after");
    assert!(c.attachments.is_empty());
    assert_eq!(c.cursor, c.text.len());
}

#[test]
fn paste_text_collapses_multiline_blocks_and_expands_on_submit() {
    let mut c = ComposerState::default();
    c.insert_str("explain ");
    c.paste_text("line 1\nline 2\nline 3\n");
    assert_eq!(c.text, "explain [pasted ~3 lines] ");

    let sub = c.take_for_submit();
    assert_eq!(sub.display_text, "explain [pasted ~3 lines]");
    assert_eq!(sub.expanded_text, "explain line 1\nline 2\nline 3");
    assert!(sub.image_data_urls.is_empty());
}

#[test]
fn paste_text_keeps_short_single_line_inline() {
    let mut c = ComposerState::default();
    c.paste_text("cargo test -p harness-cli");
    assert_eq!(c.text, "cargo test -p harness-cli");
    assert!(c.attachments.is_empty());
}

#[test]
fn backspace_and_delete_remove_attachment_tokens_atomically() {
    let mut c = ComposerState::default();
    c.attach_image(293, 400, "data:image/png;base64,AAA".to_string());
    assert_eq!(c.text, "[Image 1] ");
    // First backspace deletes trailing space, second deletes whole token.
    c.backspace();
    assert_eq!(c.text, "[Image 1]");
    assert_eq!(c.image_count(), 1);
    c.backspace();
    assert_eq!(c.text, "");
    assert_eq!(c.image_count(), 0);

    c.paste_text("a\nb\nc");
    c.move_home();
    c.delete();
    assert_eq!(c.text, " ");
    assert!(c.attachments.is_empty());
}
