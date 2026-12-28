//! Fax documents: the bilevel page images a fax carries and the encodings they travel in.
//!
//! Pure: nothing here touches the clock, the network or a file. The media engine runs the fax session
//! itself (T.30 over T.38 or G.711) and hands this process finished pages as TIFF Class F. This process
//! turns received pages into a PDF and composes pages for sending from a rasterised document.
//!
//! Hand-written over `std` rather than a crate: the encodings are fixed ITU-T code tables plus a short
//! state machine, and a dependency would be a larger decision than that.

pub mod bitmap;
mod codes;
pub mod font;
pub mod page;
pub mod pbm;
pub mod pdf;
pub mod rasteriser;
pub mod rasteriser_server;
pub mod t6;
pub mod tiff;

pub use bitmap::{Bitmap, BitmapError};
