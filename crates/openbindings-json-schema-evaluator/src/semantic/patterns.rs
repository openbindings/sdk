//! Immutable pattern interpretations belong to the Plan. Construction shares
//! completed normalized programs; each reached value call owns its search cache.
mod cache;
pub(super) mod compiler;
mod preparation;
use super::*;
use crate::pattern::{Simple, Unsupported, backtrack};
pub(super) use preparation::Programs;
use regex_automata::nfa::thompson::{
    self,
    pikevm::{Cache, PikeVM},
};

#[derive(Debug)]
pub(super) enum Program<M = Arc<Simple>> {
    Invalid(&'static str),
    Unsupported(Unsupported),
    Simple {
        matcher: M,
        work: usize,
        bytes: usize,
    },
    Vm {
        engine: PikeVM,
        work: usize,
        bytes: usize,
    },
    /// Lookaround or backreferences, matched by stepping a backtracking
    /// matcher within the search's work and storage allowances.
    Backtrack(Arc<backtrack::Program>),
    Limited(&'static str),
}
/// SDK work units charged for one backtracking step: one instruction, with
/// its set lookup or a 16-byte piece of a backreference, or one choice taken
/// back. The costliest steps measured took about 6.1 ns natively, so a search
/// at the default per-search ceiling takes about as long as the linear
/// engine's costliest measured search there (see `PATTERN-WORK.md`).
const BACKTRACK_STEP_UNITS: u64 = 16;
impl Program {
    /// Defined retained representation footprint, not allocator-wide bytes.
    /// NFA memory_usage counts representation lengths, not Vec capacities.
    fn footprint(&self) -> Option<usize> {
        let backing = match self {
            Self::Simple { matcher, .. } => matcher.heap_bytes(),
            Self::Vm { engine, .. } => engine
                .get_nfa()
                .memory_usage()
                .checked_add(2 * size_of::<usize>())?,
            Self::Backtrack(matcher) => (2 * size_of::<usize>() + size_of::<backtrack::Program>())
                .checked_add(matcher.heap_bytes())?,
            _ => 0,
        };
        Self::owner_bytes().checked_add(backing)
    }
    fn allocation_bytes(&self) -> Option<usize> {
        let owner = 16 + size_of::<Self>();
        let backing = match self {
            Self::Simple { matcher, .. } => 16 + size_of::<Simple>() + matcher.heap_bytes(),
            Self::Vm { engine, .. } => 16 + engine.get_nfa().memory_usage(),
            Self::Backtrack(matcher) => 16 + size_of::<backtrack::Program>() + matcher.heap_bytes(),
            _ => 0,
        };
        owner.checked_add(backing)
    }
    fn owner_bytes() -> usize {
        // Keep the inline matcher footprint for admission, so shared ownership
        // does not change the existing pattern memory or reservation limits.
        std::alloc::Layout::new::<[usize; 2]>()
            .extend(std::alloc::Layout::new::<Program<Simple>>())
            .expect("fixed program owner layout")
            .0
            .pad_to_align()
            .size()
    }
}

pub(super) struct Search {
    program: Arc<Program>,
    cache: Option<Cache>,
}
pub(super) enum ResultKind {
    Matched(bool),
    Invalid(&'static str),
    Unsupported(Unsupported),
    Unpaired,
}

impl Search {
    pub(super) fn new(program: &Arc<Program>, graph: &mut Graph<'_>) -> Result<Self, NoVerdict> {
        graph.tick()?;
        let cache = match program.as_ref() {
            Program::Vm { engine, .. } => Some(cache::create(engine, graph)?),
            Program::Limited(code) => return Err(decision::limit(code)),
            _ => None,
        };
        graph.tick()?;
        Ok(Self {
            program: program.clone(),
            cache,
        })
    }
    pub(super) fn evaluate(
        &mut self,
        text: Option<&str>,
        maximum_work: Option<usize>,
        graph: &mut Graph<'_>,
    ) -> Result<ResultKind, NoVerdict> {
        let matched = match self.program.as_ref() {
            Program::Invalid(message) => return Ok(ResultKind::Invalid(message)),
            Program::Unsupported(why) => return Ok(ResultKind::Unsupported(*why)),
            Program::Limited(code) => return Err(decision::limit(code)),
            Program::Simple {
                matcher,
                work,
                bytes,
            } => {
                let Some(text) = text else {
                    return Ok(ResultKind::Unpaired);
                };
                charge_search(text.len().min(*bytes), *work, maximum_work, graph)?;
                matcher.is_match(text)
            }
            Program::Vm {
                engine,
                work,
                bytes,
            } => {
                let Some(text) = text else {
                    return Ok(ResultKind::Unpaired);
                };
                let mut end = text.len();
                // An unanchored positive match in a bounded prefix proves a
                // match in the whole input. Retain the complete haystack for
                // look assertions: slicing would invent an end-of-input.
                if !engine.get_nfa().is_always_start_anchored()
                    && let Some(maximum) = maximum_work
                {
                    end = end.min((maximum / work).saturating_sub(1));
                }
                charge_search(end.min(*bytes), *work, maximum_work, graph)?;
                let matched = engine.is_match(
                    self.cache.as_mut().expect("call-local VM cache"),
                    regex_automata::Input::new(text).span(0..end),
                );
                if !matched && end < text.len() {
                    graph.tick()?;
                    return Err(decision::limit("pattern-search-work-limit"));
                }
                matched
            }
            Program::Backtrack(matcher) => {
                let Some(text) = text else {
                    return Ok(ResultKind::Unpaired);
                };
                search_backtracking(matcher, text, maximum_work, graph)?
            }
        };
        graph.tick()?;
        Ok(ResultKind::Matched(matched))
    }
}

/// Run a backtracking search within the per-search ceiling, the caller's
/// remaining work cap and the remaining storage reservation. It charges the
/// steps it took; an allowance that runs out first gives no verdict.
fn search_backtracking(
    matcher: &backtrack::Program,
    text: &str,
    maximum_work: Option<usize>,
    graph: &mut Graph<'_>,
) -> Result<bool, NoVerdict> {
    let remaining = graph.remaining();
    let ceiling = maximum_work.map_or(u64::MAX, |maximum| maximum as u64);
    let cap = remaining.work.map_or(u64::MAX, |work| work as u64);
    let searched = matcher.search(
        text,
        ceiling.min(cap) / BACKTRACK_STEP_UNITS,
        remaining.bytes,
    );
    // The stack is released when the search ends; its peak still had to fit.
    graph.charge(searched.bytes)?;
    graph.release(searched.bytes);
    let spent = searched.steps.saturating_mul(BACKTRACK_STEP_UNITS);
    match searched.found {
        Ok(matched) => {
            graph.work_units(spent)?;
            Ok(matched)
        }
        Err(backtrack::Stop::Work) if cap <= ceiling => {
            // The caller's cap ran out first: charge past it to report so.
            graph.work_units(cap.saturating_add(1))?;
            Err(decision::limit("evaluation-work-limit"))
        }
        Err(backtrack::Stop::Work) => {
            graph.work_units(spent)?;
            Err(decision::limit("pattern-search-work-limit"))
        }
        Err(backtrack::Stop::Storage) => {
            graph.work_units(spent)?;
            Err(decision::limit("semantic-analysis-memory-limit"))
        }
    }
}

fn charge_search(
    bytes: usize,
    work: usize,
    maximum: Option<usize>,
    graph: &mut Graph<'_>,
) -> Result<(), NoVerdict> {
    let units = (bytes as u64 + 1).saturating_mul(work as u64);
    // Keep cancellation, shared preparation and the caller's cumulative cap
    // precedence. The per-search ceiling prevents entry into either matcher.
    graph.work_units(units)?;
    if maximum.is_some_and(|maximum| units > maximum as u64) {
        return Err(decision::limit("pattern-search-work-limit"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
