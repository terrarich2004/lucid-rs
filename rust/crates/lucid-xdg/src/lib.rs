//! Native XDG, desktop appearance, icon resolution, and system helper CLIs for Lucid.

pub mod apps;
pub mod calfeeds;
pub mod cursor;
pub mod envtool;
pub mod github;
pub mod misc;
pub mod nautilus;
pub mod parsers;
pub mod pickfile;
pub mod resolve_icons;
pub mod startup;
pub mod steam;
pub mod templates;
pub mod users;

pub(crate) use lucid_core::{
    expand_tilde_path as expand_tilde, home_dir, is_executable_file, which_exe,
};
