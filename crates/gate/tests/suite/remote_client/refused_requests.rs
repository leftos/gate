//! A builder whose box refuses the preflight's request and says why.

use crate::remote_client::{client_case, client_gate, fallbacks};
use crate::support::{calls, events, finish, ssh_steps};

/// A preflight that ends with status 2 after the box said why it did not take the request is not routed, its line naming
/// that reason, and falls back, here to the PC.
#[test]
fn a_box_that_says_why_it_refused_the_request_is_named_and_the_run_falls_back() {
    let case = client_case("client-refused-request");
    let steps = ssh_steps(&case, "ssh", &["say-exit 2 gate: the box request is missing on standard input"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = "gate: not routed: builder's gate box did not take this run (preflight status 2): the box request is missing on standard input";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: remote builder version; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["version"]);
    assert!(!case.folder().join("builder").exists(), "nothing reached the builder");
}
