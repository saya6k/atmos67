//! One decoder per bitstream family. Each takes whole access units and
//! appends interleaved output frames for the configured speaker layout.

pub mod dts;
pub mod eac3;
pub mod ffmpeg;
pub mod joc;
pub mod truehd;
