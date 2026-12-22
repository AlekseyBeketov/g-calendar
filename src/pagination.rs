//! Bounded pagination policy shared by future Google transport adapters.
//!
//! The accumulator only exposes its values after the last page is accepted, so
//! a failed or incomplete collection cannot be mistaken for a complete read.

use serde_json::Value;
use std::collections::HashSet;
use std::error::Error;
use std::fmt;

pub const MAX_PAGES: usize = 1_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaginationError {
    InvalidResponse { code: String },
    PaginationLoop { operation: String },
    PaginationLimit,
    Incomplete,
    Failed,
    AlreadyComplete,
}

impl fmt::Display for PaginationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidResponse { code } => write!(formatter, "invalid response: {code}"),
            Self::PaginationLoop { operation } => {
                write!(formatter, "pagination loop: {operation}")
            }
            Self::PaginationLimit => formatter.write_str("invalid response: pagination_limit"),
            Self::Incomplete => formatter.write_str("pagination collection is incomplete"),
            Self::Failed => formatter.write_str("pagination collection is unusable"),
            Self::AlreadyComplete => {
                formatter.write_str("pagination collection is already complete")
            }
        }
    }
}

impl Error for PaginationError {}

/// Extracts an API page's object items. A missing `items` key is an empty page;
/// a present value must be an array containing only objects.
pub fn response_items<'a>(
    response: &'a Value,
    operation: &str,
) -> Result<&'a [Value], PaginationError> {
    let Some(object) = response.as_object() else {
        return Err(PaginationError::InvalidResponse {
            code: format!("json_{operation}"),
        });
    };
    let Some(items) = object.get("items") else {
        return Ok(&[]);
    };
    let Some(items) = items.as_array() else {
        return Err(items_error(operation));
    };
    if items.iter().any(|item| !item.is_object()) {
        return Err(items_error(operation));
    }
    Ok(items)
}

/// Matches the existing Swift boundary: only a non-empty string continues the
/// read. A missing, empty, or wrongly typed token ends the collection.
pub fn response_next_page_token(response: &Value) -> Option<&str> {
    response
        .as_object()?
        .get("nextPageToken")?
        .as_str()
        .filter(|token| !token.is_empty())
}

/// Accumulates decoded page items while tracking token loops and the hard page
/// bound. There is deliberately no accessor for partial items.
#[derive(Debug)]
pub struct PageCollector<T> {
    items: Vec<T>,
    seen_tokens: HashSet<String>,
    page_count: usize,
    complete: bool,
    failed: bool,
}

impl<T> Default for PageCollector<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            seen_tokens: HashSet::new(),
            page_count: 0,
            complete: false,
            failed: false,
        }
    }
}

impl<T> PageCollector<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Accepts one already-decoded page and returns the token to request next.
    /// A returned `None` marks the accumulator complete. Any policy error
    /// poisons it so callers cannot later publish the pages accumulated before
    /// that error.
    pub fn push_page(
        &mut self,
        items: Vec<T>,
        next_page_token: Option<&str>,
        operation: &str,
    ) -> Result<Option<String>, PaginationError> {
        if self.failed {
            return Err(PaginationError::Failed);
        }
        if self.complete {
            self.failed = true;
            return Err(PaginationError::AlreadyComplete);
        }
        if self.page_count >= MAX_PAGES {
            self.failed = true;
            return Err(PaginationError::PaginationLimit);
        }

        self.page_count += 1;
        self.items.extend(items);

        if let Some(token) = next_page_token.filter(|token| !token.is_empty()) {
            if !self.seen_tokens.insert(token.to_owned()) {
                self.failed = true;
                return Err(PaginationError::PaginationLoop {
                    operation: operation.to_owned(),
                });
            }
            // Match the source loop's limit guard before it can request page
            // 1001: page 1000 may not hand a continuation token to transport.
            if self.page_count == MAX_PAGES {
                self.failed = true;
                return Err(PaginationError::PaginationLimit);
            }
            return Ok(Some(token.to_owned()));
        }

        self.complete = true;
        Ok(None)
    }

    /// Publishes values only for a complete, error-free collection.
    pub fn finish(self) -> Result<Vec<T>, PaginationError> {
        if self.failed {
            return Err(PaginationError::Failed);
        }
        if !self.complete {
            return Err(PaginationError::Incomplete);
        }
        Ok(self.items)
    }

    pub fn page_count(&self) -> usize {
        self.page_count
    }
}

fn items_error(operation: &str) -> PaginationError {
    PaginationError::InvalidResponse {
        code: format!("items_{operation}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_PAGES, PageCollector, PaginationError, response_items, response_next_page_token,
    };
    use serde_json::{Value, json};

    fn fixture(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn real_calendar_fixtures_collect_both_pages_in_order() {
        let first = fixture(include_str!("../Tests/Fixtures/calendars-page-1.json"));
        let second = fixture(include_str!("../Tests/Fixtures/calendars-page-2.json"));
        let mut pages = PageCollector::new();

        let first_items = response_items(&first, "calendarList").unwrap();
        assert_eq!(first_items[0]["id"], "calendar-fixture-1");
        assert_eq!(
            pages
                .push_page(
                    first_items.to_vec(),
                    response_next_page_token(&first),
                    "calendarList"
                )
                .unwrap(),
            Some("cal-page-2".to_owned())
        );

        let second_items = response_items(&second, "calendarList").unwrap();
        assert!(
            pages
                .push_page(
                    second_items.to_vec(),
                    response_next_page_token(&second),
                    "calendarList"
                )
                .unwrap()
                .is_none()
        );
        let all_items = pages.finish().unwrap();
        assert_eq!(all_items.len(), 2);
        assert_eq!(all_items[1]["id"], "calendar-fixture-2");
    }

    #[test]
    fn missing_items_is_empty_but_malformed_items_are_rejected() {
        assert!(response_items(&json!({}), "eventsList").unwrap().is_empty());
        assert_eq!(
            response_items(&json!({"items": {"id": "bad"}}), "eventsList"),
            Err(PaginationError::InvalidResponse {
                code: "items_eventsList".to_owned()
            })
        );
        assert_eq!(
            response_items(&json!({"items": [{"id": "ok"}, null]}), "eventsList"),
            Err(PaginationError::InvalidResponse {
                code: "items_eventsList".to_owned()
            })
        );
    }

    #[test]
    fn empty_or_non_string_next_token_ends_collection() {
        for response in [
            json!({"nextPageToken": ""}),
            json!({"nextPageToken": 12}),
            json!({"nextPageToken": null}),
            json!({}),
        ] {
            assert_eq!(response_next_page_token(&response), None);
            let mut pages = PageCollector::new();
            assert_eq!(pages.push_page(vec![1], None, "tasksList"), Ok(None));
            assert_eq!(pages.finish().unwrap(), vec![1]);
        }
    }

    #[test]
    fn repeated_page_token_fails_and_partial_items_cannot_be_published() {
        let mut pages = PageCollector::new();
        assert_eq!(
            pages.push_page(vec!["first"], Some("again"), "tasksList"),
            Ok(Some("again".to_owned()))
        );
        assert_eq!(
            pages.push_page(vec!["second"], Some("again"), "tasksList"),
            Err(PaginationError::PaginationLoop {
                operation: "tasksList".to_owned()
            })
        );
        assert_eq!(pages.finish(), Err(PaginationError::Failed));

        let mut incomplete = PageCollector::new();
        incomplete
            .push_page(vec!["partial"], Some("next"), "tasksList")
            .unwrap();
        assert_eq!(incomplete.finish(), Err(PaginationError::Incomplete));
    }

    #[test]
    fn unique_token_chain_stops_at_one_thousand_without_page_1001() {
        let mut pages = PageCollector::new();
        let mut transport_attempts = 0;
        for index in 0..MAX_PAGES {
            transport_attempts += 1;
            let token = format!("page-{index}");
            let result = pages.push_page(Vec::<u32>::new(), Some(&token), "calendarList");
            if index + 1 == MAX_PAGES {
                assert_eq!(result, Err(PaginationError::PaginationLimit));
            } else {
                assert_eq!(result, Ok(Some(token)));
            }
        }
        assert_eq!(transport_attempts, MAX_PAGES);
        assert_eq!(pages.page_count(), MAX_PAGES);
        assert_eq!(pages.finish(), Err(PaginationError::Failed));
    }

    #[test]
    fn response_root_must_be_an_object() {
        assert_eq!(
            response_items(&json!([]), "calendarList"),
            Err(PaginationError::InvalidResponse {
                code: "json_calendarList".to_owned()
            })
        );
    }
}
