use openbindings_http_discovery::RequestError;
use std::panic::{RefUnwindSafe, UnwindSafe};

#[test]
fn request_error_preserves_auto_traits() {
    fn require_auto_traits<T: UnwindSafe + RefUnwindSafe + Send + Sync + Unpin>() {}
    require_auto_traits::<RequestError>();
}
