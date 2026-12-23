//! The answer to one tool call, before it becomes a JSON-RPC message. What a batch and the ledger need to know
//! travels in fields, so neither has to read it back out of the text.

use serde_json::Value;

#[derive(Clone, Debug)]
pub struct ImageBlock {
    pub data: String,
    pub mime_type: &'static str,
}

#[derive(Clone, Default)]
pub struct Reply {
    pub text: String,
    pub structured: Value,
    pub is_error: bool,
    pub images: Vec<ImageBlock>,
    /// What the command exited with. `None` when none ran: bad arguments, the guard, a missing folder.
    pub exit: Option<i32>,
    pub blocked: bool,
    pub timed_out: bool,
    /// Bytes this reply stands in for; 0 when it left nothing out.
    pub raw: usize,
    /// What the reply cost, when that is not the length of its text: an image's tokens, in bytes.
    pub billed: usize,
}

impl Reply {
    pub fn new(text: impl Into<String>, structured: Value) -> Reply {
        Reply { text: text.into(), structured, ..Reply::default() }
    }

    /// qx refused the call or could not do it: no command ran.
    pub fn error(text: impl Into<String>) -> Reply {
        Reply { text: text.into(), is_error: true, ..Reply::default() }
    }

    /// The exit code a batch shows for this step; qx's own when no command ran.
    pub fn code(&self) -> i32 {
        match self.exit {
            Some(code) => code,
            None if self.blocked => 126,
            None if self.timed_out => 124,
            None => i32::from(self.is_error),
        }
    }

    pub fn failed(&self) -> bool {
        self.code() != 0 || self.blocked || self.timed_out
    }

    /// qx did not run this step, as opposed to one that ran and failed.
    pub fn refused(&self) -> bool {
        self.exit.is_none() && self.is_error && !self.timed_out
    }
}
