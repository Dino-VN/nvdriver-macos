//! Error types for `librmapi`.

use nvd_uapi::{NvStatus, WireError};
use core::fmt;

/// Unified error type returned by transports and [`crate::RmSession`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibRmError {
    /// No `NVDCore` IOKit service matched in the IO Registry (kernel extension not loaded).
    DriverNotLoaded,
    /// An IOKit call returned a non-zero `kern_return_t`.
    IokitError {
        operation: &'static str,
        kern_return: i32,
    },
    /// RM API returned a non-zero [`NvStatus`].
    RmStatus(NvStatus),
    /// Wire serialization / deserialization size mismatch.
    Wire(WireError),
    /// Caller provided an invalid handle, buffer size, or parameter.
    InvalidArgument(&'static str),
    /// Unexpected reply size or kernel protocol violation.
    ProtocolError(&'static str),
    /// Feature or command is not supported by the transport / GPU.
    Unsupported(&'static str),
}

impl From<WireError> for LibRmError {
    fn from(value: WireError) -> Self {
        Self::Wire(value)
    }
}

impl From<NvStatus> for LibRmError {
    fn from(value: NvStatus) -> Self {
        Self::RmStatus(value)
    }
}

impl fmt::Display for LibRmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DriverNotLoaded => write!(
                f,
                "NVDCore kernel driver is not loaded (no IOKit service matched \"NVDCore\")"
            ),
            Self::IokitError {
                operation,
                kern_return,
            } => write!(f, "IOKit {} failed with kern_return 0x{:08x}", operation, kern_return),
            Self::RmStatus(st) => write!(f, "RM call failed: {}", st),
            Self::Wire(WireError::Length { expected, actual }) => {
                write!(f, "wire length mismatch: expected {} bytes, got {}", expected, actual)
            }
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {}", msg),
            Self::ProtocolError(msg) => write!(f, "protocol error: {}", msg),
            Self::Unsupported(msg) => write!(f, "unsupported: {}", msg),
        }
    }
}

impl std::error::Error for LibRmError {}
