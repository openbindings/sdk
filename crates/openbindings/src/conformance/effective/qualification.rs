//! Feature-gated translation for the independent corpus observer. Exercise
//! the public entry point with the same defaults as application callers.
use super::*;
pub use api::{Entry, Error as Refusal};

#[derive(Debug)]
pub struct Observation {
    pub conclusion: Conformance,
    pub rules: BTreeMap<&'static str, RuleStatus>,
    pub proof: Option<ConformantDocument>,
    pub contradiction: bool,
    assessment: api::Assessment,
}
impl Observation {
    pub fn chain(&self, entry: Entry<'_>) -> Option<api::Chain<'_>> {
        self.assessment.chain(entry)
    }
    pub fn complete(&self) -> bool {
        self.assessment.report().complete
    }
}
pub fn chain<'a>(proof: &'a ConformantDocument, entry: Entry<'_>) -> Option<api::Chain<'a>> {
    proof.native_chain(entry)
}
pub fn assess<'a>(
    bytes: &[u8],
    supplied: impl IntoIterator<Item = (&'a str, Option<Vec<u8>>)>,
) -> Result<Observation, Refusal> {
    let resources = supplied
        .into_iter()
        .map(|(uri, resource)| match resource {
            Some(bytes) => api::NativeResource::Present {
                uri: uri.into(),
                bytes,
            },
            None => api::NativeResource::Absent { uri: uri.into() },
        })
        .collect::<Vec<_>>();
    let assessment = api::assess(bytes, resources, api::Limits::default())?;
    let report = assessment.report();
    Ok(Observation {
        conclusion: report.conclusion,
        proof: assessment.conformant(),
        contradiction: report.contradiction,
        rules: report.rules.clone(),
        assessment,
    })
}
