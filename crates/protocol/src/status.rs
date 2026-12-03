#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ErrorCode {
    Cancelled = 1,
    Unknown = 2,
    InvalidArgument = 3,
    DeadlineExceeded = 4,
    NotFound = 5,
    AlreadyExists = 6,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    FailedPrecondition = 9,
    Aborted = 10,
    OutOfRange = 11,
    Unimplemented = 12,
    Internal = 13,
    Unavailable = 14,
    DataLoss = 15,
    Unauthenticated = 16,
}

impl ErrorCode {
    #[must_use]
    pub const fn from_i32(code: i32) -> Option<ErrorCode> {
        match code {
            1 => Some(ErrorCode::Cancelled),
            2 => Some(ErrorCode::Unknown),
            3 => Some(ErrorCode::InvalidArgument),
            4 => Some(ErrorCode::DeadlineExceeded),
            5 => Some(ErrorCode::NotFound),
            6 => Some(ErrorCode::AlreadyExists),
            7 => Some(ErrorCode::PermissionDenied),
            8 => Some(ErrorCode::ResourceExhausted),
            9 => Some(ErrorCode::FailedPrecondition),
            10 => Some(ErrorCode::Aborted),
            11 => Some(ErrorCode::OutOfRange),
            12 => Some(ErrorCode::Unimplemented),
            13 => Some(ErrorCode::Internal),
            14 => Some(ErrorCode::Unavailable),
            15 => Some(ErrorCode::DataLoss),
            16 => Some(ErrorCode::Unauthenticated),
            _ => None,
        }
    }

    #[must_use]
    pub const fn from_peer_i32(code: i32) -> ErrorCode {
        match ErrorCode::from_i32(code) {
            Some(code) => code,
            None => ErrorCode::Internal,
        }
    }

    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefusalScope {
    Changes,
    Filings,
    Others,
}

impl RefusalScope {
    #[must_use]
    pub const fn is_refusal(self, code: ErrorCode) -> bool {
        match self {
            RefusalScope::Changes => matches!(
                code,
                ErrorCode::InvalidArgument
                    | ErrorCode::FailedPrecondition
                    | ErrorCode::PermissionDenied
                    | ErrorCode::Aborted
                    | ErrorCode::NotFound
                    | ErrorCode::AlreadyExists
                    | ErrorCode::Unimplemented
            ),
            RefusalScope::Filings => matches!(
                code,
                ErrorCode::InvalidArgument
                    | ErrorCode::FailedPrecondition
                    | ErrorCode::PermissionDenied
                    | ErrorCode::Unimplemented
            ),
            RefusalScope::Others => matches!(
                code,
                ErrorCode::InvalidArgument
                    | ErrorCode::FailedPrecondition
                    | ErrorCode::PermissionDenied
                    | ErrorCode::NotFound
                    | ErrorCode::Unimplemented
            ),
        }
    }

    #[must_use]
    pub const fn is_refusal_i32(self, code: i32) -> bool {
        match ErrorCode::from_i32(code) {
            Some(code) => self.is_refusal(code),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_grpc_error_code_round_trips_and_ok_is_unrepresentable() {
        for raw in 1..=16 {
            let code = ErrorCode::from_i32(raw).expect("valid gRPC error code");
            assert_eq!(code.as_i32(), raw);
            assert_eq!(ErrorCode::from_peer_i32(raw), code);
        }
        for invalid in [0, -1, 17] {
            assert_eq!(ErrorCode::from_i32(invalid), None);
            assert_eq!(ErrorCode::from_peer_i32(invalid), ErrorCode::Internal);
        }
    }

    #[test]
    fn permission_denied_is_a_refusal_in_every_scope_and_ok_never_is() {
        for scope in [
            RefusalScope::Changes,
            RefusalScope::Filings,
            RefusalScope::Others,
        ] {
            assert!(scope.is_refusal(ErrorCode::PermissionDenied));
            assert!(scope.is_refusal_i32(ErrorCode::PermissionDenied.as_i32()));
            assert!(!scope.is_refusal_i32(0));
            assert!(!scope.is_refusal(ErrorCode::Unavailable));
            assert!(!scope.is_refusal(ErrorCode::Internal));
        }
    }
}
