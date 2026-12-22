use serde::{Deserialize, Serialize};

pub const ACP_PROTOCOL_VERSION: u64 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InitializeResponse {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: u64,
    #[serde(rename = "agentInfo")]
    pub agent_info: AgentInfo,
    #[serde(rename = "agentCapabilities")]
    pub agent_capabilities: AgentCapabilities,
    #[serde(rename = "authMethods")]
    pub auth_methods: Vec<String>,
}

impl InitializeResponse {
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            protocol_version: ACP_PROTOCOL_VERSION,
            agent_info: AgentInfo {
                name: name.into(),
                version: version.into(),
            },
            agent_capabilities: AgentCapabilities {
                load_session: true,
                prompt_capabilities: PromptCapabilities {
                    embedded_context: true,
                },
            },
            auth_methods: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(rename = "loadSession")]
    pub load_session: bool,
    #[serde(rename = "promptCapabilities")]
    pub prompt_capabilities: PromptCapabilities,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PromptCapabilities {
    #[serde(rename = "embeddedContext")]
    pub embedded_context: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcpErrorCode {
    ParseError,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    SessionBusy,
    SessionNotFound,
    ReconciliationRequired,
    StorageFailure,
    ProtocolVersionUnsupported,
    CursorInvalid,
    CursorExpired,
    ConfigurationMismatch,
    RecoveryConflict,
    ModelTimeout,
}

impl AcpErrorCode {
    pub const fn numeric(self) -> i32 {
        match self {
            Self::ParseError => -32700,
            Self::InvalidRequest => -32600,
            Self::MethodNotFound => -32601,
            Self::InvalidParams => -32602,
            Self::StorageFailure => -32603,
            Self::SessionBusy => -32000,
            Self::SessionNotFound => -32002,
            Self::ReconciliationRequired => -32003,
            Self::ProtocolVersionUnsupported => -32004,
            Self::CursorInvalid => -32005,
            Self::CursorExpired => -32006,
            Self::ConfigurationMismatch => -32007,
            Self::RecoveryConflict => -32008,
            Self::ModelTimeout => -32009,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::ParseError => "PARSE_ERROR",
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::MethodNotFound => "METHOD_NOT_FOUND",
            Self::InvalidParams => "INVALID_PARAMS",
            Self::SessionBusy => "SESSION_BUSY",
            Self::SessionNotFound => "SESSION_NOT_FOUND",
            Self::ReconciliationRequired => "RECONCILIATION_REQUIRED",
            Self::StorageFailure => "STORAGE_FAILURE",
            Self::ProtocolVersionUnsupported => "PROTOCOL_VERSION_UNSUPPORTED",
            Self::CursorInvalid => "CURSOR_INVALID",
            Self::CursorExpired => "CURSOR_EXPIRED",
            Self::ConfigurationMismatch => "CONFIGURATION_MISMATCH",
            Self::RecoveryConflict => "RECOVERY_CONFLICT",
            Self::ModelTimeout => "MODEL_TIMEOUT",
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CliExitCode {
    Success = 0,
    InvalidArguments = 2,
    SessionNotFound = 10,
    SessionBusy = 11,
    NeedsApproval = 20,
    NeedsReconciliation = 21,
    ConfigurationMismatch = 30,
    StorageFailure = 40,
}
