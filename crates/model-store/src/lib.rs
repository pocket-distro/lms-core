//! One shared folder of AI models for every local app.
//!
//! Implements `docs/model-store-spec-draft.md`. Apps claim the files they need,
//! so each model is downloaded once and never deleted while an app wants it.

mod download;
mod error;
mod ids;
mod model;
mod store;

pub use error::Error;
pub use ids::{AppId, Digest};
pub use model::{Model, ModelFile};
pub use store::{Cleanup, Event, Source, Store, Unused, Wanted};
