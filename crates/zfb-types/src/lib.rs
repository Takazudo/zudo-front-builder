//! Canonical shared data types for the zfb framework.
//!
//! This crate holds types that are used by multiple crates within the zfb
//! workspace, preventing code duplication and circular dependencies.

pub mod asset_urls;
pub mod audit_eligibility;
pub mod base_prefix;
pub mod build_diagnostic_sink;
pub mod build_diagnostics;
pub mod client_scripts;
pub mod console;
pub mod directory_link;
pub mod first_party;
pub mod helpers;
pub mod links;
pub mod long_path;
pub mod module_workers;
pub mod owned_runtime;
pub mod page_extensions;
pub mod page_privacy;
pub mod render_region;
pub mod scratch_layout;
pub mod segment;
pub mod text;

pub use asset_urls::{
    stable_client_script_filename, stable_client_script_relative_path, stable_client_script_url,
    DIST_ASSETS_DIR, DIST_CLIENT_SCRIPTS_DIR, STABLE_ASSETS_URL_PREFIX,
    STABLE_CLIENT_SCRIPTS_URL_PREFIX, STABLE_CSS_FILENAME, STABLE_CSS_URL, STABLE_ISLANDS_FILENAME,
    STABLE_ISLANDS_URL,
};
pub use audit_eligibility::{stage_escape_audit_eligibility, AuditEligibility};
pub use base_prefix::dev_mount_prefix;
pub use client_scripts::{
    client_script_entry_name, is_client_script_file, CLIENT_SCRIPT_EXTENSIONS, CLIENT_SCRIPT_INFIX,
};
pub use first_party::{claimed_workspace_member_names, first_party_root_for};
pub use helpers::{
    ancestor_node_modules_dirs, authored_path_is_absolute, canonicalize_existing_prefix,
    escape_html, has_node_modules_segment, import_specifier_has_query, import_specifier_query,
    import_specifier_suffix_start, json_string, normalize_path_lexical, ordinary_disk_path,
    ordinary_posix_path_string, path_is_within, path_to_posix_string,
    project_relative_posix_string, split_import_specifier_query,
};
pub use long_path::{current_dir_long, long_path_spelling};
pub use module_workers::{
    module_worker_content_hash, module_worker_filename, module_worker_filename_scoped,
    module_worker_url_specifier, module_worker_url_specifier_scoped, ModuleWorkerPathError,
    MODULE_WORKER_CSP_GLOB, MODULE_WORKER_FILENAME_PREFIX,
};
pub use page_extensions::{is_page_sidecar_file, ROUTABLE_PAGE_EXTENSIONS, SCRIPT_PAGE_EXTENSIONS};
pub use page_privacy::{
    is_routable_hidden_page_dir, path_has_private_prefix_component,
    path_has_unroutable_hidden_dir_component, PRUNED_INFRA_DIR_NAMES, WELL_KNOWN_PAGE_DIR,
};
pub use render_region::{
    render_region_marker, RenderRegionEdge, MARKER_HEAD, MARKER_ID_ATTR, MARKER_KIND_END,
    MARKER_KIND_START, MARKER_TAIL, REGION_ID_ATTR, RENDER_REGION_ATTR,
    RENDER_REGION_MARKER_PARITY_FIXTURE,
};
pub use scratch_layout::ScratchLayout;
pub use segment::Segment;
