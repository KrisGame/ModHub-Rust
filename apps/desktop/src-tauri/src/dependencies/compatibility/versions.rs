use std::cmp::Ordering::{self, Equal, Greater, Less};

use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Syntax {
    Literal,
    Fabric,
    Quilt,
    Maven,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Match,
    Mismatch,
    MissingVersion,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum VersionOrderUncertainty {
    MissingVersionNumber,
    UnsupportedFormat,
    EquivalentPrecedence,
    UnsupportedLoaderScheme,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum VersionOrder {
    Upgrade,
    Downgrade,
    Same,
    Indeterminate(VersionOrderUncertainty),
}

/// Compare two version strings under the active loader's supported version semantics.
/// Never falls back to lexicographical string ordering.
pub fn compare_versions(
    loader: &crate::providers::Loader,
    from: Option<&str>,
    to: Option<&str>,
) -> VersionOrder {
    let Some(from) = from.map(str::trim).filter(|value| !value.is_empty()) else {
        return VersionOrder::Indeterminate(VersionOrderUncertainty::MissingVersionNumber);
    };
    let Some(to) = to.map(str::trim).filter(|value| !value.is_empty()) else {
        return VersionOrder::Indeterminate(VersionOrderUncertainty::MissingVersionNumber);
    };
    if from.len() > 1024 || to.len() > 1024 {
        return VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat);
    }
    if from == to {
        return VersionOrder::Same;
    }
    let ordering = match loader {
        crate::providers::Loader::Fabric | crate::providers::Loader::Quilt => {
            let (Some(a), Some(b)) = (Semantic::parse(from), Semantic::parse(to)) else {
                return VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat);
            };
            a.cmp(&b)
        }
        crate::providers::Loader::Forge | crate::providers::Loader::NeoForge => {
            let Some(order) = maven_cmp(from, to) else {
                return VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat);
            };
            order
        }
        crate::providers::Loader::Other(_) => {
            return VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedLoaderScheme);
        }
    };
    match ordering {
        Less => VersionOrder::Upgrade,
        Greater => VersionOrder::Downgrade,
        Equal => VersionOrder::Indeterminate(VersionOrderUncertainty::EquivalentPrecedence),
    }
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().any(|byte| byte.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte))
}

pub fn evaluate(syntax: Syntax, expression: &str, version: Option<&str>) -> Verdict {
    if expression.len() > 1024 || version.is_some_and(|value| value.len() > 1024) {
        return Verdict::Unsupported;
    }
    let version = version.filter(|value| !value.trim().is_empty());
    match test(syntax, expression.trim(), version) {
        Ok(Some(true)) => Verdict::Match,
        Ok(Some(false)) => Verdict::Mismatch,
        Ok(None) if version.is_none() => Verdict::MissingVersion,
        _ => Verdict::Unsupported,
    }
}

type Test = Result<Option<bool>, ()>;

fn test(syntax: Syntax, raw: &str, actual: Option<&str>) -> Test {
    if raw == "*" || (raw.is_empty() && matches!(syntax, Syntax::Fabric | Syntax::Maven)) {
        return Ok(Some(true));
    }
    match syntax {
        Syntax::Literal => {
            let expected = raw.strip_prefix('=').unwrap_or(raw).trim();
            if !token(expected) {
                return Err(());
            }
            Ok(actual.map(|value| value == expected))
        }
        Syntax::Maven => maven_range(raw, actual),
        Syntax::Fabric | Syntax::Quilt => {
            if raw.starts_with(['[', '{', '"']) {
                let json = serde_json::from_str(raw).map_err(|_| ())?;
                return compound(syntax, &json, actual, 0);
            }
            predicates(syntax, raw, actual)
        }
    }
}

fn combine(left: Option<bool>, right: Option<bool>, all: bool) -> Option<bool> {
    if left == Some(!all) || right == Some(!all) {
        Some(!all)
    } else {
        left.zip(right).map(|_| all)
    }
}

fn compound(syntax: Syntax, value: &Value, actual: Option<&str>, depth: usize) -> Test {
    if depth > 8 {
        return Err(());
    }
    let (items, all) = match value {
        Value::String(raw) => return predicates(syntax, raw, actual),
        Value::Array(items) if depth == 0 => (items, false),
        Value::Object(object) if syntax == Syntax::Quilt && object.len() == 1 => {
            let (key, value) = object.iter().next().ok_or(())?;
            if !matches!(key.as_str(), "any" | "all") {
                return Err(());
            }
            (value.as_array().ok_or(())?, key == "all")
        }
        _ => return Err(()),
    };
    if items.is_empty() || items.len() > 32 {
        return Err(());
    }
    let mut result = Some(all);
    for item in items {
        result = combine(result, compound(syntax, item, actual, depth + 1)?, all);
    }
    Ok(result)
}

#[derive(Debug)]
struct Semantic<'a> {
    numbers: Vec<u64>,
    pre: Option<&'a str>,
}

impl<'a> Semantic<'a> {
    fn parse(value: &'a str) -> Option<Self> {
        let value = match value.split_once('+') {
            Some((base, build)) => {
                if build.is_empty() || !identifiers(build) {
                    return None;
                }
                base
            }
            None => value,
        };
        let (base, pre) = value
            .split_once('-')
            .map_or((value, None), |(base, pre)| (base, Some(pre)));
        if pre.is_some_and(|pre| !pre.is_empty() && !identifiers(pre)) {
            return None;
        }
        let numbers = numbers(base)?;
        if numbers.iter().any(|number| *number > i32::MAX as u64) {
            return None;
        }
        Some(Self { numbers, pre })
    }

    fn cmp(&self, other: &Self) -> Ordering {
        compare_numbers(&self.numbers, &other.numbers).then_with(|| match (self.pre, other.pre) {
            (None, None) => Equal,
            (None, Some(_)) => Greater,
            (Some(_), None) => Less,
            (Some(""), Some("")) => Equal,
            (Some(""), Some(_)) => Less,
            (Some(_), Some("")) => Greater,
            (Some(a), Some(b)) => {
                for (a, b) in a.split('.').zip(b.split('.')) {
                    let numeric = |part: &str| {
                        (part == "0" || !part.starts_with('0'))
                            && part.bytes().all(|c| c.is_ascii_digit())
                    };
                    let a_numeric = numeric(a);
                    let b_numeric = numeric(b);
                    let order = match (a_numeric, b_numeric) {
                        (true, true) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
                        (true, false) => Less,
                        (false, true) => Greater,
                        (false, false) => a.cmp(b),
                    };
                    if order != Equal {
                        return order;
                    }
                }
                a.split('.').count().cmp(&b.split('.').count())
            }
        })
    }
}

fn identifiers(value: &str) -> bool {
    value.split('.').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn numbers(value: &str) -> Option<Vec<u64>> {
    value
        .split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        })
        .collect()
}

fn compare_numbers(a: &[u64], b: &[u64]) -> Ordering {
    (0..a.len().max(b.len()))
        .map(|index| a.get(index).unwrap_or(&0).cmp(b.get(index).unwrap_or(&0)))
        .find(|ordering| *ordering != Equal)
        .unwrap_or(Equal)
}

fn predicates(syntax: Syntax, raw: &str, actual: Option<&str>) -> Test {
    let mut terms = raw.split_ascii_whitespace();
    let first = terms.next().ok_or(())?;
    // Quilt's documented composition is JSON any/all.
    if syntax == Syntax::Quilt && terms.clone().next().is_some() {
        return Err(());
    }
    let mut result = Some(true);
    for term in std::iter::once(first).chain(terms) {
        result = combine(result, predicate(syntax, term, actual)?, true);
    }
    Ok(result)
}

fn predicate(syntax: Syntax, term: &str, actual: Option<&str>) -> Test {
    if term == "*" {
        return Ok(Some(true));
    }
    let (operator, expected) = [">=", "<=", ">", "<", "=", "~", "^"]
        .into_iter()
        .find_map(|op| term.strip_prefix(op).map(|rest| (op, rest)))
        .unwrap_or(("", term));
    let wildcard = |part| match syntax {
        Syntax::Quilt => part == "x",
        _ => matches!(part, "x" | "X" | "*"),
    };
    let all: Vec<_> = expected.split('.').collect();
    if let Some(concrete) = all.iter().position(|part| wildcard(*part)) {
        if concrete == 0
            || !matches!(operator, "" | "=")
            || !all[concrete..].iter().all(|part| wildcard(*part))
            || (syntax == Syntax::Fabric && concrete > 2)
            || (syntax == Syntax::Quilt && (operator == "=" || all.len() != concrete + 1))
        {
            return Err(());
        }
        let length = all[..concrete].iter().map(|part| part.len()).sum::<usize>() + concrete - 1;
        let mut lower = Semantic::parse(&expected[..length]).ok_or(())?;
        if syntax == Syntax::Fabric {
            lower.pre = Some("");
        }
        return Ok(actual.and_then(Semantic::parse).and_then(|value| {
            if syntax == Syntax::Quilt {
                quilt_interval(&value, &lower, concrete)
            } else {
                Some(in_prefix(&value, &lower, concrete))
            }
        }));
    }
    if !token(expected) {
        return Err(());
    }
    let expected_semantic = Semantic::parse(expected);
    let (Some(value), Some(bound)) = (actual.and_then(Semantic::parse), expected_semantic.as_ref())
    else {
        return if matches!(operator, "" | "=") {
            Ok(actual.map(|value| value == expected))
        } else {
            Ok(None)
        };
    };
    let order = value.cmp(bound);
    if syntax == Syntax::Quilt && matches!(operator, "" | "^" | "~") {
        return Ok(quilt_interval(
            &value,
            bound,
            if operator == "~" { 2 } else { 1 },
        ));
    }
    Ok(Some(match operator {
        ">" => order == Greater,
        ">=" => order != Less,
        "<" => order == Less,
        "<=" => order != Greater,
        "^" => in_prefix(&value, bound, 1),
        "~" => in_prefix(&value, bound, 2),
        _ => order == Equal,
    }))
}

fn quilt_interval(value: &Semantic<'_>, lower: &Semantic<'_>, prefix: usize) -> Option<bool> {
    let mut upper = Semantic {
        numbers: lower
            .numbers
            .iter()
            .copied()
            .chain(std::iter::repeat(0))
            .take(prefix)
            .collect(),
        pre: None,
    };
    upper.numbers[prefix - 1] = upper.numbers[prefix - 1].checked_add(1)?;
    if upper.numbers[prefix - 1] > i32::MAX as u64 {
        return None;
    }
    Some(value.cmp(lower) != Less && value.cmp(&upper) == Less)
}

fn in_prefix(value: &Semantic<'_>, lower: &Semantic<'_>, prefix: usize) -> bool {
    value.cmp(lower) != Less
        && (0..prefix).all(|index| {
            value.numbers.get(index).unwrap_or(&0) == lower.numbers.get(index).unwrap_or(&0)
        })
}

// Maven's common numeric/qualified form. Other separators, qualifier layouts
// and arbitrary Maven tokens are left unknown instead of using SemVer order.
fn maven_version(value: &str) -> Option<(Vec<u64>, (i8, u64))> {
    let (base, qualifier) = match value.split_once('-') {
        Some((_, "")) => return None,
        Some((base, qualifier)) => (base, qualifier),
        None => (value, ""),
    };
    let qualifier = qualifier.to_ascii_lowercase();
    let (name, number) = qualifier.split_at(
        qualifier
            .find(|ch: char| ch.is_ascii_digit())
            .unwrap_or(qualifier.len()),
    );
    let rank = match (name, number.is_empty()) {
        ("alpha", _) | ("a", false) => -5,
        ("beta", _) | ("b", false) => -4,
        ("milestone", _) | ("m", false) => -3,
        ("rc" | "cr", _) => -2,
        ("snapshot", true) => -1,
        ("" | "final" | "ga" | "release", true) => 0,
        ("sp", _) => 1,
        _ => return None,
    };
    Some((
        numbers(base)?,
        (
            rank,
            if number.is_empty() {
                0
            } else {
                number.parse().ok()?
            },
        ),
    ))
}

fn maven_cmp(left: &str, right: &str) -> Option<Ordering> {
    if left == right {
        return Some(Equal);
    }
    if let (Some((a, av)), Some((b, bv))) = (left.split_once('-'), right.split_once('-'))
        && a == b
        && numbers(a).is_some()
        && let (Some(av), Some(bv)) = (numbers(av), numbers(bv))
    {
        return Some(compare_numbers(&av, &bv));
    }
    let (a, qa) = maven_version(left)?;
    let (b, qb) = maven_version(right)?;
    Some(compare_numbers(&a, &b).then_with(|| qa.cmp(&qb)))
}

fn maven_range(mut raw: &str, actual: Option<&str>) -> Test {
    let mut result = Some(false);
    let mut previous_upper: Option<&str> = None;
    loop {
        let open = raw.as_bytes().first().copied().ok_or(())?;
        if !matches!(open, b'[' | b'(') {
            // Bare Maven versions are recommendations, not hard singletons.
            return Err(());
        }
        let end = raw.find([']', ')']).ok_or(())?;
        let close = raw.as_bytes()[end];
        let bounds = &raw[1..end];
        let (minimum, maximum) = bounds.split_once(',').unwrap_or((bounds, bounds));
        if let Some(previous) = previous_upper
            && (previous.is_empty()
                || minimum.trim().is_empty()
                || !matches!(maven_cmp(minimum.trim(), previous), Some(Equal | Greater)))
        {
            return Err(());
        }
        previous_upper = Some(maximum.trim());
        let matched = if let Some((lower, upper)) = bounds.split_once(',') {
            let (lower, upper) = (lower.trim(), upper.trim());
            if (lower.is_empty() && (open != b'(' || upper.is_empty()))
                || (upper.is_empty() && close != b')')
                || (!lower.is_empty() && !token(lower))
                || (!upper.is_empty() && !token(upper))
                || matches!(maven_cmp(lower, upper), Some(Greater))
                || (maven_cmp(lower, upper) == Some(Equal) && (open != b'[' || close != b']'))
            {
                return Err(());
            }
            let lower = if lower.is_empty() {
                Some(true)
            } else {
                actual
                    .and_then(|value| maven_cmp(value, lower))
                    .map(|order| order == Greater || (open == b'[' && order == Equal))
            };
            let upper = if upper.is_empty() {
                Some(true)
            } else {
                actual
                    .and_then(|value| maven_cmp(value, upper))
                    .map(|order| order == Less || (close == b']' && order == Equal))
            };
            combine(lower, upper, true)
        } else if open == b'[' && close == b']' && token(bounds.trim()) {
            actual
                .and_then(|value| maven_cmp(value, bounds.trim()))
                .map(|order| order == Equal)
        } else {
            return Err(());
        };
        result = combine(result, matched, false);
        raw = raw[end + 1..].trim_start();
        if raw.is_empty() {
            return Ok(result);
        }
        raw = raw.strip_prefix(',').ok_or(())?.trim_start();
    }
}
