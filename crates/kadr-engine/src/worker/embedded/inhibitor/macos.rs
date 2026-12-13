use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
};
use tokio_util::sync::CancellationToken;

use super::REASON;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        level: u32,
        name: CFStringRef,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

struct Assertion(u32);

impl Assertion {
    fn acquire(kind: &str, name: &CFString) -> Option<Self> {
        const ASSERTION_LEVEL_ON: u32 = 255;
        let kind = CFString::new(kind);
        let mut id = 0;
        // The CFStrings and the output pointer remain valid throughout the call.
        let result = unsafe {
            IOPMAssertionCreateWithName(
                kind.as_concrete_TypeRef(),
                ASSERTION_LEVEL_ON,
                name.as_concrete_TypeRef(),
                &mut id,
            )
        };
        if result == 0 { Some(Self(id)) } else { None }
    }
}

impl Drop for Assertion {
    fn drop(&mut self) {
        // This ID was returned by a successful IOKit call and has a single owner.
        unsafe { IOPMAssertionRelease(self.0) };
    }
}

pub(super) async fn inhibit(stop: CancellationToken) {
    if stop.is_cancelled() {
        return;
    }
    let _assertions = {
        let name = CFString::new(REASON);
        [
            Assertion::acquire("PreventUserIdleSystemSleep", &name),
            Assertion::acquire("PreventUserIdleDisplaySleep", &name),
        ]
    };
    stop.cancelled().await;
}
