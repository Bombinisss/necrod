//! nec-wire — see necrod/docs/ARCHITECTURE.md §4.
//! M0 scaffold placeholder.

/// Crate identity marker (lets the workspace build + smoke-test wiring).
pub fn crate_name() -> &'static str {
    "nec_wire"
}

#[cfg(test)]
mod tests {
    #[test]
    fn builds() {
        assert_eq!(super::crate_name(), "nec_wire");
    }
}
