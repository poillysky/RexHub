//! Local adapter signatures over `rexhub_text::pack_bleed` (pure helpers).

use rexhub_text::pack_bleed as tpb;
use serde_json::Value;

pub fn format_size_gb(size: f64) -> String {
    tpb::format_size_gb(size)
}

pub fn is_public_download_link(link: Option<&str>) -> bool {
    tpb::is_public_download_link(link)
}

pub fn parse_ed2k_link(link: &str) -> Option<Value> {
    tpb::parse_ed2k_link(link)
}

pub fn parse_magnet_link(link: &str) -> Option<Value> {
    tpb::parse_magnet_link(link)
}

pub fn normalize_ed2k_links(ed2k_links: Option<&Value>, fallback_link: &str) -> Vec<String> {
    tpb::normalize_ed2k_links(ed2k_links, Some(fallback_link))
}

pub fn is_unsplit_multi_hash_row(
    hash_: &str,
    filename: &str,
    title: &str,
    ed2k_links: Option<&Value>,
    fallback_link: &str,
) -> bool {
    tpb::is_unsplit_multi_hash_row(
        Some(hash_),
        Some(filename),
        Some(title),
        ed2k_links,
        Some(fallback_link),
    )
}

pub fn links_for_resource_hash(
    hash_: &str,
    ed2k_links: Option<&Value>,
    fallback_link: &str,
    filename: &str,
    title: &str,
    unsplit: Option<bool>,
) -> Vec<String> {
    tpb::links_for_resource_hash(
        Some(hash_),
        ed2k_links,
        Some(fallback_link),
        Some(filename),
        Some(title),
        unsplit,
    )
}

pub fn get_description_field(description: Option<&str>, label: &str) -> Option<String> {
    tpb::get_description_field(description, label)
}

pub fn is_pack_bleed_item(
    title: Option<&str>,
    name: Option<&str>,
    description: Option<&str>,
    hash_: Option<&str>,
    ed2k_link: Option<&str>,
    ed2k_links: Option<&Value>,
) -> bool {
    tpb::is_pack_bleed_item(title, name, description, hash_, ed2k_link, ed2k_links)
}

#[allow(clippy::too_many_arguments)]
pub fn own_maker_codes_for_index_row(
    prefix: &str,
    filename: Option<&str>,
    title: Option<&str>,
    film: Option<&str>,
    resource: Option<&str>,
    description: Option<&str>,
    hash_: Option<&str>,
    ed2k_links: Option<&Value>,
    ed2k_link: Option<&str>,
) -> (Vec<String>, bool) {
    tpb::own_maker_codes_for_index_row(
        prefix,
        filename,
        title,
        film,
        resource,
        description,
        hash_,
        ed2k_links,
        ed2k_link,
    )
}

pub fn image_url_matches_maker_code(url: &str, code: &str) -> bool {
    tpb::image_url_matches_maker_code(url, code)
}

pub fn is_jacket_cover_url(url: &str) -> bool {
    tpb::is_jacket_cover_url(url)
}

pub fn gallery_preview_images(images: Option<&Value>) -> Vec<String> {
    tpb::gallery_preview_images(images)
}

pub fn pick_covers_for_code(code: &str, images: Option<&Value>, limit: usize) -> Vec<String> {
    tpb::pick_covers_for_code(code, images, limit)
}

pub fn pick_previews_for_resource(
    hash_: &str,
    name: &str,
    ed2k_links: Option<&Value>,
    fallback_link: &str,
    preview_images: &Value,
    title: Option<&str>,
) -> Vec<String> {
    tpb::pick_previews_for_resource(
        hash_,
        Some(name),
        ed2k_links,
        Some(fallback_link),
        Some(preview_images),
        title,
    )
}
