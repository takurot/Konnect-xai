#[allow(clippy::all, warnings)]
pub mod gen;

pub mod builders;
mod chamfer;
pub use chamfer::FootprintChamfers;
pub mod client;
mod endpoint;
mod pad_offset;
pub use pad_offset::FootprintPadOffsets;
mod presentation;
pub use presentation::{
    normalize_footprint_field, normalize_footprint_graphic_geometry, FootprintPresentation,
};
pub mod project_links;
pub mod socket;
pub mod transform;
pub mod types;

pub use client::{
    is_transport_unreachable, unreachable_reason, ApiStatusError, BoardTargetError,
    IpcDocumentObservationError, IpcFailure, IpcSchematicIdentityUnsupported, KiCadIpcClient,
    PingOutcome, TransportUnreachable, UnreachableReason,
};
pub use endpoint::redact_endpoint;
pub use socket::{candidate_socket_paths, detect_ipc_address};
pub use types::*;
