// The same three observations drive detached host records and native views.
// None denotes an absent constraint, Some reports exact kind membership.
pub(crate) const fn accepts(membership: Option<bool>) -> bool {
    !matches!(membership, Some(false))
}
