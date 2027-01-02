//! Rust Video Engine prototype for macOS. Keep the decoder on one worker.
//! The current renderer accepts 8-bit, left-sited, limited BT.709 YUV420P.
//! For a window, bind the Metal surface at initialization and present after draw.
//!
//! ```no_run
//! use rust_video_engine::{decode::Decoder, gpu};
//! let mut source = Decoder::open(std::path::Path::new("sample.mp4"))?;
//! let info = source.info();
//! let renderer = gpu::Gpu::new(&gpu::instance(), info, None)?;
//! let turn = 1; // clockwise, 90 degrees
//! let target = renderer.target(turn);
//! let view = target.create_view(&Default::default());
//! renderer.upload.write(&source.read(41)?);
//! renderer.draw(&view, info.size(turn), turn, true)?;
//! # Ok::<(), anyhow::Error>(())
//! ```
pub mod audio;
pub mod cache;
pub mod decode;
pub mod dialogue;
pub mod exact;
pub mod gpu;
pub mod mcp;
pub mod proxy;
mod spill;
pub mod surface;
pub mod timeline;
pub mod whisper;
