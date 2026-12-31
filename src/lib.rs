//! OR Network: the program of one OpenRecord on another computer of the
//! local network.
//!
//! `app` talks with OpenRecord, `transport` is the boundary to what carries
//! the program, `link` is what does, `play` and `decode` make pictures and
//! sound of it again.

pub mod app;
pub mod book;
mod card;
pub mod decode;
pub mod link;
pub mod play;
pub mod settings;
pub mod system;
pub mod texts;
pub mod time;
pub mod transport;
