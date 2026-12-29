//! Selection policy over a stable, ordered view. The host supplies facts and
//! the support predicate. No JSON, payload or context crosses this boundary.
pub(super) enum Address<K, S> {
    Binding(K),
    Operation(K, Option<S>),
}

pub(super) enum Refusal<B> {
    UnknownOperation,
    NoBinding,
    Ambiguous(Vec<B>),
}

pub(super) trait Routing {
    type Key: Copy;
    type Operation;
    type Binding;

    fn operation(&self, name: Self::Key) -> Option<Self::Operation>;
    fn binding(&self, key: Self::Key) -> Option<Self::Binding>;
    fn belongs(&self, binding: &Self::Binding, operation: &Self::Operation) -> bool;
    fn candidates(&self, operation: &Self::Operation) -> impl Iterator<Item = Self::Binding>;
    fn supports(&self, binding: &Self::Binding) -> bool;
}

// Ordered selections use an immutable snapshot. Cloned cursors must replay
// the same keys independently, including duplicates.
pub(super) fn route<V, S>(
    view: &V,
    address: Address<V::Key, S>,
) -> Result<V::Binding, Refusal<V::Binding>>
where
    V: Routing,
    S: Iterator<Item = V::Key> + Clone,
{
    let (name, ordered) = match address {
        Address::Binding(key) => return view.binding(key).ok_or(Refusal::NoBinding),
        Address::Operation(name, ordered) => (name, ordered),
    };
    let op = view.operation(name).ok_or(Refusal::UnknownOperation)?;
    if let Some(keys) = ordered {
        // Inspect even the tail before requesting any support information.
        for key in keys.clone() {
            if !view.binding(key).is_some_and(|b| view.belongs(&b, &op)) {
                return Err(Refusal::NoBinding);
            }
        }
        for key in keys {
            let binding = view.binding(key).ok_or(Refusal::NoBinding)?;
            if view.supports(&binding) {
                return Ok(binding);
            }
        }
        return Err(Refusal::NoBinding);
    }
    let mut supported = view.candidates(&op).filter(|b| view.supports(b));
    let first = supported.next().ok_or(Refusal::NoBinding)?;
    if let Some(second) = supported.next() {
        return Err(Refusal::Ambiguous(
            [first, second].into_iter().chain(supported).collect(),
        ));
    }
    Ok(first)
}
