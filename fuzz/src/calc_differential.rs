//! Build a tree from postfix instructions. Only the engine sees infix syntax.
use bigdecimal::BigDecimal;
use common_flow::calc::{ArithmeticMode, CalcError, DecimalContext, Expression};
use std::collections::BTreeMap;

const MAX_NODES: usize = 63;
const MAX_DEPTH: usize = 10;
const MAX_SOURCE: usize = 1024;
const SCALE: u32 = 6;
const UNIT: i128 = 10_i128.pow(SCALE);
const PRECISION: u32 = 18;

type Bindings = BTreeMap<&'static str, i32>;

enum Tree<'a> {
    Number(&'a str),
    Variable(&'static str),
    Unary(char, Box<Self>),
    Binary(char, Box<Self>, Box<Self>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Variant {
    Original,
    Grouped,
    Swap,
    Rename,
}

fn generate(data: &[u8]) -> Option<(&str, Tree<'_>, Bindings)> {
    let input = super::text(data, 256)?;
    let mut tokens = input.split_ascii_whitespace().peekable();
    let x = if let Some(value) = tokens.peek()?.strip_prefix("x=") {
        let x = value.parse::<i32>().ok()?;
        tokens.next();
        x
    } else {
        7
    };
    let vars = [("x", x), ("x1", -2), ("x`rate", 3), ("茶", 5)].into();
    let mut stack = Vec::new();
    for (index, token) in tokens.enumerate() {
        if index >= MAX_NODES {
            return None;
        }
        let (tree, depth) = match token {
            "+" | "-" | "*" => {
                let (right, rd) = stack.pop()?;
                let (left, ld) = stack.pop()?;
                (
                    Tree::Binary(token.chars().next()?, Box::new(left), Box::new(right)),
                    1 + usize::max(ld, rd),
                )
            }
            "neg" | "pos" => {
                let (child, depth) = stack.pop()?;
                (
                    Tree::Unary(if token == "neg" { '-' } else { '+' }, Box::new(child)),
                    depth + 1,
                )
            }
            "x" => (Tree::Variable("x"), 1),
            "x1" => (Tree::Variable("x1"), 1),
            "q" => (Tree::Variable("x`rate"), 1),
            "茶" => (Tree::Variable("茶"), 1),
            "?" => (Tree::Variable("missing"), 1),
            _ => (Tree::Number(token), 1),
        };
        if depth > MAX_DEPTH {
            return None;
        }
        stack.push((tree, depth));
    }
    let (tree, _) = stack.pop()?;
    stack.is_empty().then_some((input, tree, vars))
}

impl Tree<'_> {
    fn render(&self, variant: Variant, min_precedence: u8) -> String {
        let grouped = variant == Variant::Grouped;
        let (body, precedence) = match self {
            Self::Number(n) => return n.to_string(),
            Self::Variable("x") if variant == Variant::Rename => return "fresh".into(),
            Self::Variable("x`rate") => return r"`x\`rate`".into(),
            Self::Variable(name) => return name.to_string(),
            Self::Unary(sign, child) => (format!("{sign}{}", child.render(variant, 3)), 3),
            Self::Binary(op, left, right) => {
                let (left, right) = if variant == Variant::Swap && matches!(op, '+' | '*') {
                    (right, left)
                } else {
                    (left, right)
                };
                // The grammar associates to the left. Keep an equally strong
                // right subtree grouped, even for + and *.
                let p = if *op == '*' { 2 } else { 1 };
                let left = left.render(variant, p);
                let right = right.render(variant, p + 1);
                (format!("{left} {op} {right}"), p)
            }
        };
        if grouped {
            format!("(\t{body} )")
        } else if precedence < min_precedence {
            format!("({body})")
        } else {
            body
        }
    }
}

#[derive(Debug, PartialEq)]
enum Expected {
    Value(i128),
    NegativeZero,
    Unbound,
}

impl Expected {
    fn value_and_sign(self) -> Option<(i128, bool)> {
        match self {
            Self::Value(n) => Some((n, n < 0)),
            Self::NegativeZero => Some((0, true)),
            Self::Unbound => None,
        }
    }
}

// A coefficient represents either whole units or millionths. Never parse
// decimal text as a float, even when the final result would be integral.
fn literal(token: &str, unit: i128) -> Option<i128> {
    let (whole, fraction) = match token.split_once('.') {
        None => (token, ""),
        Some((whole, fraction)) if unit == UNIT && !fraction.is_empty() => (whole, fraction),
        _ => return None,
    };
    if whole.is_empty() || fraction.len() > SCALE as usize {
        return None;
    }
    let mut digits = whole.bytes().chain(fraction.bytes());
    let coefficient = digits.try_fold(0_i128, |n, b| {
        if !b.is_ascii_digit() {
            return None;
        }
        n.checked_mul(10)?.checked_add(i128::from(b - b'0'))
    })?;
    coefficient.checked_mul(unit / 10_i128.pow(fraction.len() as u32))
}

// None means out of domain. An unbound variable is an in-domain error.
// Visit both branches even for that error so the bounds hold for the entire tree.
fn reference(tree: &Tree, vars: &Bindings, mode: ArithmeticMode) -> Option<Expected> {
    use Expected::{Unbound, Value};
    let (unit, limit) = match mode {
        ArithmeticMode::LegacyF64 => (1, 1_i128 << 53),
        ArithmeticMode::Decimal(_) => (UNIT, 10_i128.pow(PRECISION) - 1),
    };
    // The integer determines every nonzero sign. Only a Legacy zero needs
    // the extra sign bit, including when it feeds another operation.
    let (value, negative_if_zero) = match tree {
        Tree::Number(token) => (literal(token, unit)?, false),
        Tree::Variable(name) => match vars.get(name) {
            Some(value) => (i128::from(*value).checked_mul(unit)?, false),
            None => return Some(Unbound),
        },
        Tree::Unary(sign, child) => {
            let Some((n, negative)) = reference(child, vars, mode)?.value_and_sign() else {
                return Some(Unbound);
            };
            if *sign == '-' {
                (n.checked_neg()?, !negative)
            } else {
                (n, negative)
            }
        }
        Tree::Binary(op, left, right) => {
            let left = reference(left, vars, mode)?.value_and_sign();
            let right = reference(right, vars, mode)?.value_and_sign();
            let (Some((a, neg_a)), Some((b, neg_b))) = (left, right) else {
                return Some(Unbound);
            };
            match op {
                // Exact cancellation gives +0. Only two negative zeros
                // sum to -0, with subtraction reversing the right sign.
                '+' => (a.checked_add(b)?, neg_a && neg_b),
                '-' => (a.checked_sub(b)?, neg_a && !neg_b),
                '*' => {
                    let product = a.checked_mul(b)?;
                    if product % unit != 0 {
                        return None;
                    }
                    (product / unit, neg_a ^ neg_b)
                }
                _ => unreachable!(),
            }
        }
    };
    if mode == ArithmeticMode::LegacyF64 && value == 0 && negative_if_zero {
        return Some(Expected::NegativeZero);
    }
    (-limit..=limit).contains(&value).then_some(Value(value))
}

#[derive(Debug)]
enum Answer {
    Legacy(f64),
    Decimal(BigDecimal),
}

impl PartialEq for Answer {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Legacy(a), Self::Legacy(b)) => a.to_bits() == b.to_bits(),
            (Self::Decimal(a), Self::Decimal(b)) => a == b,
            _ => false,
        }
    }
}

fn evaluate(source: &str, vars: &Bindings, mode: ArithmeticMode) -> Result<Answer, CalcError> {
    let lookup = |name: &str| {
        vars.get(name)
            .copied()
            .ok_or_else(|| format!("unbound {name}"))
    };
    match mode {
        ArithmeticMode::LegacyF64 => Expression::parse(source)?
            .evaluate(|name| lookup(name).map(f64::from))
            .map(Answer::Legacy),
        ArithmeticMode::Decimal(context) => Expression::parse_decimal(source, context)?
            .evaluate_decimal(|name| lookup(name).map(BigDecimal::from))
            .map(Answer::Decimal),
    }
}

fn decimal_mode() -> ArithmeticMode {
    ArithmeticMode::Decimal(DecimalContext {
        precision: PRECISION.into(),
        division_scale: SCALE.into(),
        ..Default::default()
    })
}

fn check(
    data: &[u8],
    mut engine: impl FnMut(&str, &Bindings, ArithmeticMode) -> Result<Answer, CalcError>,
) {
    let Some((input, tree, vars)) = generate(data) else {
        return;
    };
    let mut renamed = vars.clone();
    let x = renamed.remove("x").unwrap();
    assert!(renamed.insert("fresh", x).is_none());
    for mode in [ArithmeticMode::LegacyF64, decimal_mode()] {
        let Some(expected) = reference(&tree, &vars, mode) else {
            continue;
        };
        let expected = match (mode, expected) {
            (_, Expected::Unbound) => Err(CalcError::EvalError("unbound missing".into())),
            (_, Expected::NegativeZero) => Ok(Answer::Legacy(-0.0)),
            (ArithmeticMode::LegacyF64, Expected::Value(n)) => Ok(Answer::Legacy(n as f64)),
            (ArithmeticMode::Decimal(_), Expected::Value(n)) => {
                Ok(Answer::Decimal(BigDecimal::new(n.into(), SCALE.into())))
            }
        };
        let original = tree.render(Variant::Original, 0);
        if original.len() > MAX_SOURCE {
            continue;
        }
        let mut compare = |variant: Variant, source: &str, bindings: &Bindings| {
            let observed = engine(source, bindings, mode);
            assert!(
                expected == observed,
                "mode={mode:?} original={original:?} bindings={vars:?} \
                 transformation={variant:?} source={source:?} transformed_bindings={bindings:?} \
                 input={input:?} expected={expected:?} observed={observed:?}"
            );
        };
        compare(Variant::Original, &original, &vars);
        for (variant, bindings) in [
            (Variant::Grouped, &vars),
            (Variant::Swap, &vars),
            (Variant::Rename, &renamed),
        ] {
            if expected.is_err() && variant == Variant::Swap {
                continue;
            }
            let transformed = tree.render(variant, 0);
            if transformed.len() <= MAX_SOURCE && transformed != original {
                compare(variant, &transformed, bindings);
            }
        }
    }
}

pub fn calc_differential(data: &[u8]) {
    check(data, evaluate);
}

#[cfg(test)]
mod tests;
