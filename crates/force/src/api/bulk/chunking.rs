//! Detects SOQL clauses that turn off Bulk API 2.0 automatic PK chunking.
//!
//! Bulk API 2.0 splits a large query job into record-ID ranges (PK chunking)
//! on its own, for objects that support it. That is what keeps a
//! hundred-million-row extract under the query and cursor time limits. It
//! needs no header: `Sforce-Enable-PKChunking` is a Bulk API 1.0 header.
//!
//! Some clauses make Salesforce run the job unchunked, which is slower and
//! can time out. [`chunking_blockers`] finds them, and
//! [`BulkHandler::create_query_job`](super::BulkHandler::create_query_job)
//! logs a `tracing` warning when a query has any.

use std::fmt;

/// A SOQL clause that turns off automatic PK chunking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChunkingBlocker {
    /// A top-level `ORDER BY`.
    OrderBy,
    /// A top-level `LIMIT`.
    Limit,
    /// A nested `SELECT`: a child subquery or a semi-join.
    Subquery,
    /// A `WHERE` condition on the `Id` field.
    IdFilter,
}

impl fmt::Display for ChunkingBlocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OrderBy => "ORDER BY",
            Self::Limit => "LIMIT",
            Self::Subquery => "a subquery",
            Self::IdFilter => "a WHERE filter on Id",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Open,
    Close,
    Other,
}

/// Splits SOQL into lowercase words and parentheses, dropping string
/// literals, so `WHERE Name = 'order by'` has no `order` word.
fn tokens(soql: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = soql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                while let Some(inner) = chars.next() {
                    match inner {
                        '\\' => {
                            chars.next();
                        }
                        '\'' => break,
                        _ => {}
                    }
                }
                out.push(Token::Other);
            }
            '(' => out.push(Token::Open),
            ')' => out.push(Token::Close),
            c if c.is_alphanumeric() || c == '_' || c == '.' => {
                let mut word = c.to_lowercase().collect::<String>();
                while let Some(&next) = chars.peek() {
                    if next.is_alphanumeric() || next == '_' || next == '.' {
                        word.extend(next.to_lowercase());
                        chars.next();
                    } else {
                        break;
                    }
                }
                out.push(Token::Word(word));
            }
            c if c.is_whitespace() => {}
            _ => out.push(Token::Other),
        }
    }
    out
}

fn is_word(token: Option<&Token>, expected: &str) -> bool {
    matches!(token, Some(Token::Word(word)) if word == expected)
}

/// Returns the clauses in `soql` that turn off automatic PK chunking, in the
/// order they first appear. An empty list means the query can be chunked
/// (if its object supports chunking).
///
/// This is a token scan, not a SOQL parser. It ignores string literals and
/// counts `ORDER BY` and `LIMIT` only outside parentheses.
///
/// # Examples
///
/// ```
/// use force::api::bulk::{ChunkingBlocker, chunking_blockers};
///
/// assert!(chunking_blockers("SELECT Id FROM Account WHERE Industry = 'Tech'").is_empty());
/// assert_eq!(
///     chunking_blockers("SELECT Id FROM Account ORDER BY Name LIMIT 10"),
///     [ChunkingBlocker::OrderBy, ChunkingBlocker::Limit]
/// );
/// ```
#[must_use]
pub fn chunking_blockers(soql: &str) -> Vec<ChunkingBlocker> {
    let tokens = tokens(soql);
    let mut found = Vec::new();
    let mut add = |blocker| {
        if !found.contains(&blocker) {
            found.push(blocker);
        }
    };
    let mut depth = 0usize;
    let mut in_where = false;
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1);
        match token {
            Token::Open => {
                depth += 1;
                if is_word(next, "select") {
                    add(ChunkingBlocker::Subquery);
                }
            }
            Token::Close => depth = depth.saturating_sub(1),
            Token::Word(word) if depth == 0 => match word.as_str() {
                "where" => in_where = true,
                "order" if is_word(next, "by") => {
                    in_where = false;
                    add(ChunkingBlocker::OrderBy);
                }
                "limit" => {
                    in_where = false;
                    add(ChunkingBlocker::Limit);
                }
                "group" | "having" | "offset" | "with" | "for" => in_where = false,
                "id" if in_where => add(ChunkingBlocker::IdFilter),
                _ => {}
            },
            Token::Word(word) if in_where && word == "id" => add(ChunkingBlocker::IdFilter),
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_filtered_query_can_be_chunked() {
        assert_eq!(
            chunking_blockers(
                "SELECT Id, Name, (Owner.Name) FROM Account WHERE CreatedDate > LAST_YEAR AND AccountId != null"
            ),
            []
        );
    }

    #[test]
    fn order_by_and_limit_block_chunking_in_order_once() {
        assert_eq!(
            chunking_blockers("select Id from Contact order by LastName limit 5 OFFSET 0"),
            [ChunkingBlocker::OrderBy, ChunkingBlocker::Limit]
        );
        assert_eq!(
            chunking_blockers("SELECT Id FROM Contact LIMIT 5 ORDER BY Name LIMIT 6"),
            [ChunkingBlocker::Limit, ChunkingBlocker::OrderBy]
        );
    }

    #[test]
    fn subqueries_and_semi_joins_block_chunking() {
        assert_eq!(
            chunking_blockers(
                "SELECT Id, (SELECT Id FROM Contacts ORDER BY Name LIMIT 1) FROM Account"
            ),
            [ChunkingBlocker::Subquery]
        );
        assert_eq!(
            chunking_blockers(
                "SELECT Id FROM Contact WHERE AccountId IN (SELECT Id FROM Account WHERE Id != null)"
            ),
            [ChunkingBlocker::Subquery, ChunkingBlocker::IdFilter]
        );
    }

    #[test]
    fn a_where_filter_on_id_blocks_chunking_but_selecting_id_does_not() {
        assert_eq!(
            chunking_blockers(
                "SELECT Id FROM Account WHERE Name = 'x' AND (Id > '001000000000001')"
            ),
            [ChunkingBlocker::IdFilter]
        );
        assert_eq!(
            chunking_blockers("SELECT Id FROM Account WHERE Name = 'x' GROUP BY Id"),
            []
        );
    }

    #[test]
    fn string_literals_are_ignored() {
        assert_eq!(
            chunking_blockers(
                r"SELECT Id FROM Account WHERE Name = 'order by limit (select id) it\'s' AND Industry = 'Id'"
            ),
            []
        );
    }

    #[test]
    fn blockers_read_as_clauses() {
        let names: Vec<String> = [
            ChunkingBlocker::OrderBy,
            ChunkingBlocker::Limit,
            ChunkingBlocker::Subquery,
            ChunkingBlocker::IdFilter,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            names,
            ["ORDER BY", "LIMIT", "a subquery", "a WHERE filter on Id"]
        );
    }
}
