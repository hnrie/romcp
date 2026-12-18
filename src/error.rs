use rmcp::ErrorData as McpError;
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error(
        "disallowed URL (use create.roblox.com/docs or robloxapi.github.io/ref with no credentials or custom port): {0}"
    )]
    DisallowedUrl(String),

    #[error("HTTP request failed for {url}: {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("unexpected HTTP status {status} for {url}: {message}")]
    HttpStatus {
        url: String,
        status: u16,
        message: String,
    },

    #[error("parse error ({context}): {message}")]
    Parse { context: String, message: String },

    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    pub fn parse(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Parse {
            context: context.into(),
            message: message.into(),
        }
    }

    pub fn into_mcp_error(self) -> McpError {
        match self {
            AppError::InvalidInput(msg) => McpError::invalid_params(msg, None),
            err @ AppError::DisallowedUrl(_) => McpError::invalid_params(err.to_string(), None),
            AppError::NotFound(msg) => McpError::resource_not_found(msg, None),
            other => McpError::internal_error(other.to_string(), None),
        }
    }
}

impl From<AppError> for McpError {
    fn from(value: AppError) -> Self {
        value.into_mcp_error()
    }
}
