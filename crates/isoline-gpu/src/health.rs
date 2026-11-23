//! The state of a GPU device ([`GpuHealth`], issue #125), written by wgpu's
//! device-lost callback and uncaptured-error handler.

use std::fmt;

/// What [`crate::Gpu::health`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GpuHealth {
    /// No loss and no uncaptured error so far.
    Ok,
    /// The device works, but wgpu reported errors outside an error scope
    /// (bakes capture their own errors, so these come from elsewhere: a
    /// driver problem, an internal wgpu error).
    Degraded {
        /// How many uncaptured errors so far.
        errors: u64,
        /// The last of them.
        last_error: String,
    },
    /// The device is lost and every bake on it fails: drop the `Gpu` and
    /// create a new one ([`crate::Gpu::reset`]).
    Lost {
        reason: String,
        /// The last uncaptured error before or after the loss, if any.
        last_error: Option<String>,
    },
}

impl GpuHealth {
    pub fn is_ok(&self) -> bool {
        *self == GpuHealth::Ok
    }

    pub fn is_lost(&self) -> bool {
        matches!(self, GpuHealth::Lost { .. })
    }
}

impl fmt::Display for GpuHealth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GpuHealth::Ok => f.write_str("ok"),
            GpuHealth::Degraded { errors, last_error } => {
                let s = if *errors == 1 { "" } else { "s" };
                write!(f, "{errors} uncaptured GPU error{s}, last: {last_error}")
            }
            GpuHealth::Lost { reason, .. } => write!(f, "GPU device lost: {reason}"),
        }
    }
}

/// The recorded state behind [`GpuHealth`].
#[derive(Debug, Default)]
pub(crate) struct State {
    pub(crate) lost: Option<String>,
    errors: u64,
    last_error: Option<String>,
}

impl State {
    /// The device was lost. The first reason is kept.
    pub(crate) fn lose(&mut self, reason: String) {
        self.lost.get_or_insert(reason);
    }

    /// An uncaptured error.
    pub(crate) fn error(&mut self, message: String) {
        self.errors += 1;
        self.last_error = Some(message);
    }

    pub(crate) fn snapshot(&self) -> GpuHealth {
        match (&self.lost, &self.last_error) {
            (Some(reason), last) => GpuHealth::Lost {
                reason: reason.clone(),
                last_error: last.clone(),
            },
            (None, Some(last)) => GpuHealth::Degraded {
                errors: self.errors,
                last_error: last.clone(),
            },
            (None, None) => GpuHealth::Ok,
        }
    }
}

/// The reason of a loss as wgpu's callback reports it.
pub(crate) fn lost_reason(reason: wgpu::DeviceLostReason, message: &str) -> String {
    let kind = match reason {
        wgpu::DeviceLostReason::Destroyed => "destroyed",
        wgpu::DeviceLostReason::Unknown => "driver or device error",
    };
    if message.is_empty() {
        kind.to_string()
    } else {
        format!("{kind}: {message}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ok_then_degraded_then_lost() {
        let mut s = State::default();
        assert_eq!(s.snapshot(), GpuHealth::Ok);
        assert!(s.snapshot().is_ok());

        s.error("first".into());
        s.error("second".into());
        let h = s.snapshot();
        assert_eq!(
            h,
            GpuHealth::Degraded {
                errors: 2,
                last_error: "second".into()
            }
        );
        assert!(!h.is_ok() && !h.is_lost());
        assert_eq!(h.to_string(), "2 uncaptured GPU errors, last: second");

        s.lose(lost_reason(wgpu::DeviceLostReason::Unknown, "TDR"));
        // A later loss report does not replace the first reason.
        s.lose("again".into());
        let h = s.snapshot();
        assert!(h.is_lost());
        assert_eq!(
            h,
            GpuHealth::Lost {
                reason: "driver or device error: TDR".into(),
                last_error: Some("second".into())
            }
        );
        assert_eq!(
            h.to_string(),
            "GPU device lost: driver or device error: TDR"
        );
    }

    #[test]
    fn lost_without_errors() {
        let mut s = State::default();
        s.lose(lost_reason(wgpu::DeviceLostReason::Destroyed, ""));
        assert_eq!(
            s.snapshot(),
            GpuHealth::Lost {
                reason: "destroyed".into(),
                last_error: None
            }
        );
    }
}
