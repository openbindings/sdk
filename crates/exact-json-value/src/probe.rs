//! Isolated feasibility instrumentation. Count every SDK source parse or native rendering,
//! including incidental schema parses, on the executing thread.
use std::cell::Cell;
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    pub scratch: usize,
    pub numerals: usize,
    pub parses: usize,
    pub exports: usize,
    pub base64: usize,
    pub bridges: usize,
    pub captures: usize,
}
thread_local! {static COUNTS:Cell<Counts>=Cell::new(Counts::default());}
pub fn take() -> Counts {
    COUNTS.take()
}
macro_rules! event {
    ($name:ident,$field:ident) => {
        pub(crate) fn $name() {
            let mut c = COUNTS.get();
            c.$field += 1;
            COUNTS.set(c)
        }
    };
}
event!(parsed, parses);
event!(exported, exports);
event!(encoded, base64);
event!(bridge, bridges);
event!(capture, captures);

event!(numeral, numerals);
event!(scratch, scratch);
