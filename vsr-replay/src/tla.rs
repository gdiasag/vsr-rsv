//! A parser for the TLA+ values TLC prints into `.dot` node labels.
//!
//! # Why a real parser
//!
//! Mocket's own reader ([`GraphImpl.readState`] in the Java tree) splits
//! each label on `/\\`, asserts the conjunct count, then pulls each
//! variable apart with `split("(")`, `split("@@")`, `split(":>")`. That
//! works only for one spec's exact variable set, in one order, at one
//! nesting depth — and its node-id extraction, `str.substring(str.indexOf
//! ("messages"))`, additionally assumes `messages` is the first variable
//! printed. It is not for our specs (TLC prints `rep_sent_dvc` first), so
//! none of that approach carries over even as a starting point.
//!
//! Parsing the grammar properly instead costs about as much and is
//! spec-agnostic: the same code reads `VR_INC_RESEND.tla`'s states,
//! `VR_STATE_TRANSFER.tla`'s states, and anything else TLC dumps.
//!
//! # The grammar TLC actually emits
//!
//! Observed by running TLC on `VR_INC_RESEND.tla` and decoding the labels:
//!
//! ```text
//! /\ rep_status = <<Normal, ViewChange, Normal>>
//! /\ rep_peer_op_number = <<<<0, 0, 0>>, <<0, 0, 0>>, <<0, 0, 0>>>>
//! /\ rep_recv_dvc = <<{}, {[view_number |-> 2, type |-> DoViewChangeMsg, ...]}, {}>>
//! /\ replicas = 1..3
//! /\ messages = ([view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 1,
//!                 source |-> 2] :> 1 @@ [... dest |-> 3 ...] :> 0)
//! ```
//!
//! Two things are worth noticing before writing any code against this.
//!
//! **Functions over `1..N` print as tuples.** Because `replicas == 1..3`,
//! every `rep_*` variable arrives as `<<a, b, c>>` rather than the
//! `(s1 :> a @@ s2 :> b)` form Mocket's Raft spec produced. Both forms
//! appear in our states — `messages` uses `:>`/`@@` — so both are parsed,
//! and [`TlaValue::as_replica_function`] papers over the difference.
//!
//! **`messages` is a bag, and zero counts are load-bearing.** `Discard`
//! decrements a message's delivery count to 0 but leaves the key in the
//! domain, and `SendDVC`'s quorum check counts exactly those zero-count
//! entries. A membership-based diff (which is what Mocket's
//! `findConsumedMessage` does) would see no change at all across a
//! `ReceiveMatchingSVC`. Counts are therefore preserved here, and
//! the per-spec `action` modules diff on them.
//!
//! [`GraphImpl.readState`]: https://github.com/Disaster-Tolerance/Mocket

use std::collections::BTreeMap;
use std::fmt;

/// A parsed TLA+ value.
///
/// `Record` and `Function` both use [`BTreeMap`] so that equality and
/// printing are insensitive to the order TLC happened to print fields in,
/// and so diffs are reproducible.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TlaValue {
    /// A model value or bare identifier: `Normal`, `ViewChange`, `Nil`,
    /// `v1`, `StartViewChangeMsg`, `TRUE`. TLC gives us no way to tell a
    /// declared constant from an operator name here, and nothing downstream
    /// needs to, so they share one variant.
    Name(String),
    Int(i64),
    /// `<<a, b, c>>` — also how TLC prints a function whose domain is
    /// `1..N`, which is every one of our per-replica variables.
    Tuple(Vec<TlaValue>),
    /// `{a, b}`
    Set(Vec<TlaValue>),
    /// `[field |-> value, ...]`
    Record(BTreeMap<String, TlaValue>),
    /// `(k :> v @@ k2 :> v2)` — an explicit function, used by `messages`
    /// (key = the message record, value = pending delivery count).
    Function(BTreeMap<TlaValue, TlaValue>),
    /// `1..3`, kept unevaluated because that is how `replicas` prints and
    /// expanding it would lose the distinction on a round trip.
    Range(i64, i64),
}

impl TlaValue {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            TlaValue::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&str> {
        match self {
            TlaValue::Name(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_seq(&self) -> Option<&[TlaValue]> {
        match self {
            TlaValue::Tuple(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_set(&self) -> Option<&[TlaValue]> {
        match self {
            TlaValue::Set(v) => Some(v),
            _ => None,
        }
    }

    pub fn field(&self, name: &str) -> Option<&TlaValue> {
        match self {
            TlaValue::Record(m) => m.get(name),
            _ => None,
        }
    }

    /// Reads a per-replica variable as a map from replica id (1-based) to
    /// value, accepting either shape TLC may print it in: a tuple, when
    /// the domain is `1..N` (what our specs produce), or an explicit
    /// function, when it is not.
    pub fn as_replica_function(&self) -> Option<BTreeMap<u32, &TlaValue>> {
        match self {
            TlaValue::Tuple(items) => Some(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i as u32 + 1, v))
                    .collect(),
            ),
            TlaValue::Function(m) => m
                .iter()
                .map(|(k, v)| k.as_int().map(|i| (i as u32, v)))
                .collect(),
            _ => None,
        }
    }

    /// Reads `messages` as the spec's bag: message record -> pending
    /// delivery count. An empty bag prints as `<<>>`, i.e. an empty tuple,
    /// which is why that case is accepted here.
    pub fn as_bag(&self) -> Option<BTreeMap<&TlaValue, i64>> {
        match self {
            TlaValue::Tuple(items) if items.is_empty() => Some(BTreeMap::new()),
            TlaValue::Function(m) => m.iter().map(|(k, v)| v.as_int().map(|c| (k, c))).collect(),
            _ => None,
        }
    }
}

impl fmt::Display for TlaValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TlaValue::Name(n) => write!(f, "{n}"),
            TlaValue::Int(n) => write!(f, "{n}"),
            TlaValue::Range(a, b) => write!(f, "{a}..{b}"),
            TlaValue::Tuple(items) => {
                write!(f, "<<")?;
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{v}")?;
                }
                write!(f, ">>")
            }
            TlaValue::Set(items) => {
                write!(f, "{{")?;
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{v}")?;
                }
                write!(f, "}}")
            }
            TlaValue::Record(fields) => {
                write!(f, "[")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k} |-> {v}")?;
                }
                write!(f, "]")
            }
            TlaValue::Function(map) => {
                write!(f, "(")?;
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        write!(f, " @@ ")?;
                    }
                    write!(f, "{k} :> {v}")?;
                }
                write!(f, ")")
            }
        }
    }
}

/// One state from a `.node` file: the variable assignments of a single
/// TLC state, keyed by variable name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlaState {
    pub vars: BTreeMap<String, TlaValue>,
}

impl TlaState {
    pub fn get(&self, var: &str) -> Option<&TlaValue> {
        self.vars.get(var)
    }

    /// The variable names whose values differ, in sorted order. The basis
    /// of both the action differ and the failure report.
    pub fn changed_vars<'a>(&'a self, other: &'a TlaState) -> Vec<&'a str> {
        let mut names: Vec<&str> = self
            .vars
            .keys()
            .chain(other.vars.keys())
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
            .into_iter()
            .filter(|n| self.vars.get(*n) != other.vars.get(*n))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    /// Byte offset into the input where parsing stopped.
    pub at: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at byte {})", self.message, self.at)
    }
}

impl std::error::Error for ParseError {}

/// Parses a whole `.dot` node label: a sequence of `/\ var = value`
/// conjuncts.
///
/// The label as it appears in the file has `\n` and `\\` as literal
/// two-character escapes; [`unescape_label`] undoes that first. TLC's
/// pretty-printer also breaks long values across those `\n`s with leading
/// indentation, so conjuncts cannot simply be split on the newline — the
/// value parser consumes exactly one value and the scanner then looks for
/// the next `/\` at the start of a line.
pub fn parse_state(label: &str) -> Result<TlaState, ParseError> {
    let text = unescape_label(label);
    let mut parser = Parser::new(&text);
    let mut vars = BTreeMap::new();
    loop {
        parser.skip_trivia();
        if parser.at_end() {
            break;
        }
        parser.expect("/\\")?;
        parser.skip_trivia();
        let name = parser.ident()?;
        parser.skip_trivia();
        parser.expect("=")?;
        let value = parser.value()?;
        vars.insert(name, value);
    }
    if vars.is_empty() {
        return Err(ParseError {
            message: "no conjuncts found in state label".into(),
            at: 0,
        });
    }
    Ok(TlaState { vars })
}

/// Parses a single TLA+ value. Public so the action differ can build
/// expected message records from literals in tests.
pub fn parse_value(text: &str) -> Result<TlaValue, ParseError> {
    let mut parser = Parser::new(text);
    let v = parser.value()?;
    parser.skip_trivia();
    if !parser.at_end() {
        return Err(ParseError {
            message: format!(
                "trailing input after value: {:?}",
                &parser.rest()[..20.min(parser.rest().len())]
            ),
            at: parser.pos,
        });
    }
    Ok(v)
}

/// Undoes the escaping `path_generator.py` copies straight out of the
/// `.dot` file: `\n` for a line break and `\\` for a backslash. Order
/// matters — `\\n` in the file is a backslash followed by the letter n,
/// not a newline — so this walks the string once rather than doing two
/// passes of `replace`.
pub fn unescape_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Parser { input, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn at_end(&self) -> bool {
        self.rest().is_empty()
    }

    fn err<T>(&self, message: impl Into<String>) -> Result<T, ParseError> {
        Err(ParseError {
            message: message.into(),
            at: self.pos,
        })
    }

    fn skip_trivia(&mut self) {
        let skipped = self.rest().len() - self.rest().trim_start().len();
        self.pos += skipped;
    }

    fn eat(&mut self, tok: &str) -> bool {
        if self.rest().starts_with(tok) {
            self.pos += tok.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, tok: &str) -> Result<(), ParseError> {
        if self.eat(tok) {
            Ok(())
        } else {
            self.err(format!(
                "expected {tok:?}, found {:?}",
                &self.rest()[..16.min(self.rest().len())]
            ))
        }
    }

    fn ident(&mut self) -> Result<String, ParseError> {
        let rest = self.rest();
        let len = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if len == 0 {
            return self.err("expected an identifier");
        }
        self.pos += len;
        Ok(rest[..len].to_string())
    }

    /// One value, plus any `:> v @@ ...` function tail that follows it.
    fn value(&mut self) -> Result<TlaValue, ParseError> {
        let first = self.atom()?;
        self.skip_trivia();
        if !self.rest().starts_with(":>") {
            return Ok(first);
        }
        // An explicit function: k :> v @@ k2 :> v2 @@ ...
        let mut map = BTreeMap::new();
        let mut key = first;
        loop {
            self.expect(":>")?;
            let val = self.atom()?;
            map.insert(key, val);
            self.skip_trivia();
            if !self.eat("@@") {
                break;
            }
            key = self.atom()?;
            self.skip_trivia();
        }
        Ok(TlaValue::Function(map))
    }

    fn atom(&mut self) -> Result<TlaValue, ParseError> {
        self.skip_trivia();
        if self.eat("<<") {
            let items = self.comma_list(">>")?;
            return Ok(TlaValue::Tuple(items));
        }
        if self.eat("{") {
            let items = self.comma_list("}")?;
            return Ok(TlaValue::Set(items));
        }
        if self.eat("[") {
            return self.record();
        }
        if self.eat("(") {
            // A parenthesised value — this is how TLC wraps an explicit
            // function, so the inner `value` call picks up the `:>` tail.
            let inner = self.value()?;
            self.skip_trivia();
            self.expect(")")?;
            return Ok(inner);
        }
        self.number_or_name()
    }

    fn number_or_name(&mut self) -> Result<TlaValue, ParseError> {
        let rest = self.rest();
        let negative = rest.starts_with('-');
        let digits = rest[usize::from(negative)..]
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len() - usize::from(negative));
        if digits > 0 {
            let end = usize::from(negative) + digits;
            let n: i64 = rest[..end].parse().map_err(|e| ParseError {
                message: format!("bad integer {:?}: {e}", &rest[..end]),
                at: self.pos,
            })?;
            self.pos += end;
            // `a..b` is a range, not two integers.
            if self.eat("..") {
                let hi = match self.number_or_name()? {
                    TlaValue::Int(hi) => hi,
                    other => {
                        return self.err(format!("expected an integer after `..`, got {other}"))
                    }
                };
                return Ok(TlaValue::Range(n, hi));
            }
            return Ok(TlaValue::Int(n));
        }
        let name = self.ident()?;
        Ok(TlaValue::Name(name))
    }

    fn record(&mut self) -> Result<TlaValue, ParseError> {
        let mut fields = BTreeMap::new();
        self.skip_trivia();
        if self.eat("]") {
            return Ok(TlaValue::Record(fields));
        }
        loop {
            self.skip_trivia();
            let name = self.ident()?;
            self.skip_trivia();
            self.expect("|->")?;
            let value = self.value()?;
            fields.insert(name, value);
            self.skip_trivia();
            if self.eat(",") {
                continue;
            }
            self.expect("]")?;
            return Ok(TlaValue::Record(fields));
        }
    }

    fn comma_list(&mut self, close: &str) -> Result<Vec<TlaValue>, ParseError> {
        let mut items = Vec::new();
        self.skip_trivia();
        if self.eat(close) {
            return Ok(items);
        }
        loop {
            items.push(self.value()?);
            self.skip_trivia();
            if self.eat(",") {
                continue;
            }
            self.expect(close)?;
            return Ok(items);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> TlaValue {
        TlaValue::Name(s.into())
    }

    #[test]
    fn parses_the_scalar_and_collection_forms() {
        assert_eq!(parse_value("42").unwrap(), TlaValue::Int(42));
        assert_eq!(parse_value("-7").unwrap(), TlaValue::Int(-7));
        assert_eq!(parse_value("Normal").unwrap(), name("Normal"));
        assert_eq!(parse_value("1..3").unwrap(), TlaValue::Range(1, 3));
        assert_eq!(parse_value("<<>>").unwrap(), TlaValue::Tuple(vec![]));
        assert_eq!(parse_value("{}").unwrap(), TlaValue::Set(vec![]));
        assert_eq!(
            parse_value("<<Normal, ViewChange>>").unwrap(),
            TlaValue::Tuple(vec![name("Normal"), name("ViewChange")])
        );
    }

    #[test]
    fn parses_nested_tuples_as_our_per_replica_variables_print() {
        // rep_peer_op_number is a function of replica -> function of
        // replica -> Nat, which TLC prints as a tuple of tuples.
        let v = parse_value("<<<<0, 0, 0>>, <<0, 1, 0>>, <<0, 0, 0>>>>").unwrap();
        let per_replica = v.as_replica_function().unwrap();
        assert_eq!(per_replica.len(), 3);
        assert_eq!(
            per_replica[&2].as_replica_function().unwrap()[&2],
            &TlaValue::Int(1)
        );
    }

    #[test]
    fn parses_a_message_record() {
        let v = parse_value(
            "[view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 1, source |-> 2]",
        )
        .unwrap();
        assert_eq!(
            v.field("type").unwrap().as_name(),
            Some("StartViewChangeMsg")
        );
        assert_eq!(v.field("dest").unwrap().as_int(), Some(1));
    }

    /// The bag form, with the zero counts that `Discard` leaves behind and
    /// that `SendDVC`'s quorum check depends on.
    #[test]
    fn parses_the_messages_bag_preserving_zero_counts() {
        let v = parse_value(
            "([view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 1, source |-> 2] :> 0 \
             @@ [view_number |-> 2, type |-> StartViewChangeMsg, dest |-> 3, source |-> 2] :> 1)",
        )
        .unwrap();
        let bag = v.as_bag().unwrap();
        assert_eq!(bag.len(), 2, "a delivered message stays in the domain");
        assert_eq!(bag.values().copied().collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn an_empty_bag_prints_as_an_empty_tuple() {
        assert_eq!(parse_value("<<>>").unwrap().as_bag().unwrap().len(), 0);
    }

    /// TLC's pretty-printer breaks long values across lines with leading
    /// indentation; conjuncts therefore cannot be recovered by splitting on
    /// the newline.
    #[test]
    fn tolerates_values_wrapped_across_lines() {
        let label = "/\\ a = [ x |-> 1,\\n    y |-> 2 ]\\n/\\ b = <<1,\\n  2>>";
        let s = parse_state(label).unwrap();
        assert_eq!(s.get("a").unwrap().field("y").unwrap().as_int(), Some(2));
        assert_eq!(s.get("b").unwrap().as_seq().unwrap().len(), 2);
    }

    #[test]
    fn field_order_does_not_affect_equality() {
        let a = parse_value("[x |-> 1, y |-> 2]").unwrap();
        let b = parse_value("[y |-> 2, x |-> 1]").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn changed_vars_reports_only_what_moved() {
        let a = parse_state("/\\ v = <<1, 1, 1>>\\n/\\ w = 0").unwrap();
        let b = parse_state("/\\ v = <<1, 2, 1>>\\n/\\ w = 0").unwrap();
        assert_eq!(a.changed_vars(&b), vec!["v"]);
    }

    #[test]
    fn reports_where_a_malformed_label_failed() {
        let err = parse_state("/\\ v = <<1, 2").unwrap_err();
        assert!(err.message.contains("expected"), "{err}");
    }
}
