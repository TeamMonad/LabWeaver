pub mod api;
pub mod client;
mod enrollment;
mod lifecycle;
pub mod store;
pub mod validation;
pub mod worker;
pub use persistence::HttpError as Error;
#[must_use]
pub fn downstream() -> Error {
    Error::unavailable("Downstream service unavailable")
}
