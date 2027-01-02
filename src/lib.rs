// RSPDF-owned code: GPL v3 only with the permission in LICENSE-EXCEPTION.
#[cfg(windows)]
pub mod auxiliary_client;
pub mod auxiliary_protocol;
#[cfg(windows)]
pub mod auxiliary_server;
#[cfg(windows)]
pub mod encode;
pub mod engine;
#[cfg(windows)]
pub mod experimental_qpdf;
#[cfg(windows)]
pub mod native_pdfium;
pub mod png;
#[cfg(windows)]
pub mod sandbox;
#[doc(hidden)]
pub mod startup_trace;
pub mod text;
#[cfg(windows)]
pub mod transaction;

#[cfg(windows)]
pub mod update;
