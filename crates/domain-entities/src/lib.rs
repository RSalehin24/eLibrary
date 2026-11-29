//! Entity recognition for book-information lines, pure (planning: entities README): which field
//! a `label: value` line names, who the people in a value are, and what date a text gives. All
//! word lists come from lexicons of the ruleset and match whole tokens only.

mod dates;
mod duplicate;
mod editions;
mod evidence;
mod labels;
mod orgs;
mod people;
mod series;
mod split;
mod templates;

pub use dates::{Months, PartialDate, parse_date};
pub use duplicate::{
    AuthorOverlap, CandidateFacts, Comparison, Decision, Outcome, ProbeFacts, Reason,
    classify_match,
};
pub use editions::{Ordinals, edition_number};
pub use evidence::{
    EXTRACTOR, Found, Source, found, found_credits, person_confidence, ratio_confidence,
};
pub use labels::{Field, InfoLine, Labels, Role, parse_info_line};
pub use orgs::{Org, OrgLexicons, OrgVerdict, assess_org};
pub use people::{Credit, NameLexicons, Person, Verdict, assess, credits};
pub use series::{Series, parse_series};
pub use split::split_list;
pub use templates::{Assigned, Choice, Matched, Slot, Template, TemplateSet};
