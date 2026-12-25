//! Chinese forum title cleaning, fake-shell detection and language checks
//! (`app/search/forum_title/`).

mod actors;
mod china;
mod clean;
mod codes;
mod fake;
mod patterns;
mod shells;
mod titles;

pub use china::strip_china_studio_and_code;
pub use clean::clean_forum_zh_title;
pub use codes::{needle_ext_is_full_match, strip_code_tokens};
pub use fake::{is_fake_forum_title, is_fake_forum_title_fast, is_short_kana_nick};
pub use patterns::META_SHELL_SCORE_LEN;
pub use shells::{is_ai_resolution_shell, strip_ai_resolution_noise};
pub use titles::{
    is_indexable_forum_title, is_likely_chinese, is_likely_japanese, looks_like_bare_actor_title,
    prefer_chinese_segment,
};
