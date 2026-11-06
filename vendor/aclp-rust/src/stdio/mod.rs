mod connect_process;
mod frame_reader;
mod frame_writer;
mod serve_streams;
mod stream_options;

pub use connect_process::{
    DEFAULT_KILL_TIMEOUT, DEFAULT_MAX_STDERR_BYTES, Diagnostics, MAX_KILL_TIMEOUT, ProcessOptions,
    connect_process,
};
pub use frame_reader::{FrameReader, MAX_FRAME_BYTES_LIMIT};
pub use frame_writer::{DropReason, SendResult};
pub use serve_streams::{
    ClosureReason, MessageTransport, TransportClosure, TransportLimits, TransportState,
    serve_stdio, serve_streams,
};
pub use stream_options::{DEFAULT_MAX_QUEUED_BYTES, StdioError, StreamOptions};
