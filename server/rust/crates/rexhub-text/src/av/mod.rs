//! AV maker-code parsing, extraction, keys and query patterns (`app/search/av/`).

pub mod code_read;
pub mod extract;
pub mod keys;
pub mod parse;
pub mod patterns;
pub mod prefixes;

pub use code_read::{
    CodeReadProfile, infer_code_read, resolve_code_read, resolve_code_read_with_entry,
};
pub use extract::{clamp_std_code_digits, clamp_std_code_digits_with_profile, extract_maker_codes};
pub use keys::{code_sort_key, std_code_key, std_code_key_default};
pub use parse::{
    ParsedMakerCode, is_av_code_keyword, is_uncensored_maker_code, maker_code_parts,
    normalize_maker_code, parse_maker_code,
};
pub use patterns::{
    AvCodeBoundaryRe, build_av_code_boundary_re, build_av_code_continuation_reject,
    build_av_code_ilike_patterns, escape_ilike,
};
pub use prefixes::{
    canonical_prefix, date6_prefix_labels, is_western_studio_prefix, prefix_aliases,
    prefix_canonical_map, prefix_key, prefix_shape_map, prefixes_equivalent, resolve_maker_shape,
    western_key, western_studio_prefixes,
};
