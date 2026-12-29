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
    fn kind(binding: &Self::Binding) -> String;
    fn supports(&self, kind: &str) -> bool;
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
    use program::{Action, START, STEPS};
    let (direct, name, ordered) = match address {
        Address::Binding(key) => (true, key, None),
        Address::Operation(name, ordered) => (false, name, ordered),
    };
    let mut cursor = ordered.clone();
    let operation = std::cell::OnceCell::new();
    let op = || operation.get().expect("identified operation");
    let mut candidates = None;
    let mut current = None;
    let mut saved = Vec::new();
    let mut support = std::collections::HashMap::new();
    let mut state = START;
    loop {
        let (action, yes, no) = STEPS[state as usize];
        let observed = match action {
            Action::Direct => direct,
            Action::Lookup => {
                current = view.binding(name);
                current.is_some()
            }
            Action::Identify => view
                .operation(name)
                .is_some_and(|v| operation.set(v).is_ok()),
            Action::Ordered => ordered.is_some(),
            Action::Advance => {
                let key = cursor.as_mut().expect("ordered list").next();
                current = key.and_then(|k| view.binding(k));
                key.is_some()
            }
            Action::Belongs => current.as_ref().is_some_and(|b| view.belongs(b, op())),
            Action::Rewind => {
                cursor = ordered.clone();
                true
            }
            Action::SupportsKindOnce => {
                let kind = V::kind(current.as_ref().expect("admitted binding"));
                let cached = support.get(&kind).copied();
                match program::support(cached.is_some()) {
                    program::Support::Recall => cached.expect("observed kind"),
                    program::Support::QueryAndStore => {
                        let answer = view.supports(&kind);
                        support.insert(kind, answer);
                        answer
                    }
                }
            }
            Action::Candidates => {
                candidates = Some(view.candidates(op()));
                true
            }
            Action::Next => {
                current = candidates.as_mut().expect("enumeration").next();
                current.is_some()
            }
            Action::Save => {
                saved.push(current.take().expect("supported binding"));
                true
            }
            Action::Empty => saved.is_empty(),
            Action::Single => saved.len() == 1,
            Action::Choose => return Ok(current.expect("selected binding")),
            Action::Sole => return Ok(saved.pop().expect("sole binding")),
            Action::Ambiguous => return Err(Refusal::Ambiguous(saved)),
            Action::Unknown => return Err(Refusal::UnknownOperation),
            Action::Missing => return Err(Refusal::NoBinding),
        };
        state = if observed { yes } else { no };
    }
}

mod program;

// The native SDK does not yet have a peer carrier. Its build-time generator
// exercises the response policy directly, without a public SDK entry point.
#[cfg(test)]
mod identity;
#[cfg(test)]
mod kinds;
