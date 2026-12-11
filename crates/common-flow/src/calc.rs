//! Bounded arithmetic AST. Legacy v1 f64 and explicit decimal semantics never mix.
use bigdecimal::{BigDecimal, RoundingMode, Signed, ToPrimitive, Zero};

const MAX_DEPTH: usize = 64;
const MAX_TOKENS: usize = 4096;
const MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum CalcError {
    ParseError(String),
    EvalError(String),
}

impl std::fmt::Display for CalcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ParseError(msg) => write!(f, "calc parse error: {msg}"),
            Self::EvalError(msg) => write!(f, "calc eval error: {msg}"),
        }
    }
}

impl std::error::Error for CalcError {}

pub fn evaluate_calc(
    expression: &str,
    lookup: impl Fn(&str) -> Result<f64, String>,
) -> Result<f64, CalcError> {
    Expression::parse(expression)?.evaluate(lookup)
}

// A flat postfix program avoids recursive evaluation/drop of long arithmetic chains.
#[derive(Debug, Clone, PartialEq)]
pub struct Expression {
    mode: ArithmeticMode,
    instructions: Vec<Instruction>,
}

#[derive(Debug, Clone, PartialEq)]
enum Instruction {
    Number(String),
    Variable(String),
    Unary(Unary),
    Binary(Binary),
}

#[derive(Debug, Clone, PartialEq)]
enum Unary {
    Negate,
    Floor,
    Ceil,
    Round,
    Abs,
}
#[derive(Debug, Clone, PartialEq)]
enum Binary {
    Add,
    Subtract,
    Multiply,
    Divide,
    RoundScale,
}

impl Expression {
    pub fn parse(source: &str) -> Result<Self, CalcError> {
        Self::parse_mode(source, ArithmeticMode::LegacyF64)
    }

    pub fn parse_decimal(source: &str, context: DecimalContext) -> Result<Self, CalcError> {
        context.validate()?;
        Self::parse_mode(source, ArithmeticMode::Decimal(context))
    }

    pub fn mode(&self) -> ArithmeticMode {
        self.mode
    }

    fn parse_mode(source: &str, mode: ArithmeticMode) -> Result<Self, CalcError> {
        let mut parser = Parser {
            tokens: tokenize(source, mode)?,
            decimal: matches!(mode, ArithmeticMode::Decimal(_)),
            pos: 0,
            instructions: Vec::new(),
        };
        parser.expr(0)?;
        if parser.peek().is_some() {
            return Err(CalcError::ParseError("unexpected trailing token".into()));
        }
        Ok(Self {
            mode,
            instructions: parser.instructions,
        })
    }

    pub fn variables(&self) -> impl Iterator<Item = &str> {
        self.instructions
            .iter()
            .filter_map(|instruction| match instruction {
                Instruction::Variable(name) => Some(name.as_str()),
                _ => None,
            })
    }

    pub(crate) fn instruction_count(&self) -> usize {
        self.instructions.len()
    }

    /// Explicit v1 JSON projection for domain adapters. This intentionally emits
    /// a JSON f64 number, unlike FlowValue's fidelity-preserving Decimal tag.
    pub fn evaluate_legacy_json(
        &self,
        lookup: impl Fn(&str) -> Result<f64, String>,
    ) -> Result<serde_json::Value, CalcError> {
        let value = self.evaluate(lookup)?;
        if value.fract() == 0.0 && value.abs() < 1e15 {
            Ok(serde_json::Value::from(value as i64))
        } else {
            Ok(serde_json::Value::Number(
                serde_json::Number::from_f64(value).expect("finite legacy result"),
            ))
        }
    }

    pub fn evaluate(&self, lookup: impl Fn(&str) -> Result<f64, String>) -> Result<f64, CalcError> {
        if self.mode != ArithmeticMode::LegacyF64 {
            return Err(CalcError::EvalError(
                "use evaluate_decimal for Decimal expressions".into(),
            ));
        }
        let mut stack = Vec::new();
        for instruction in &self.instructions {
            let value = match instruction {
                Instruction::Number(value) => {
                    value.parse::<f64>().expect("validated legacy number")
                }
                Instruction::Variable(name) => lookup(name).map_err(CalcError::EvalError)?,
                Instruction::Unary(op) => {
                    let value: f64 = stack.pop().expect("validated unary operand");
                    match op {
                        Unary::Negate => -value,
                        Unary::Floor => value.floor(),
                        Unary::Ceil => value.ceil(),
                        Unary::Round => value.round(),
                        Unary::Abs => value.abs(),
                    }
                }
                Instruction::Binary(op) => {
                    let right = stack.pop().expect("validated right operand");
                    let left = stack.pop().expect("validated left operand");
                    match op {
                        Binary::RoundScale => unreachable!("decimal only"),
                        Binary::Add => left + right,
                        Binary::Subtract => left - right,
                        Binary::Multiply => left * right,
                        Binary::Divide => {
                            if right == 0.0 {
                                return Err(CalcError::EvalError("division by zero".into()));
                            }
                            left / right
                        }
                    }
                }
            };
            if !value.is_finite() {
                return Err(CalcError::EvalError(
                    "calculation requires finite numbers and results".into(),
                ));
            }
            stack.push(value);
        }
        Ok(stack.pop().expect("validated expression has a result"))
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(String),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
    Comma,
}

fn ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_' || ch == '$'
}
fn ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

fn tokenize(source: &str, mode: ArithmeticMode) -> Result<Vec<Token>, CalcError> {
    tokenize_with_identifiers(source, mode, |_, _| {})
}

/// Return decoded identifier tokens with their original UTF-8 byte ranges.
/// Includes function names; numbers, whitespace and quoting remain untouched.
/// Uses the same lexical rules and source/token limits as expression parsing.
pub fn identifier_spans(
    source: &str,
    mode: ArithmeticMode,
) -> Result<Vec<(std::ops::Range<usize>, String)>, CalcError> {
    let mut identifiers = Vec::new();
    tokenize_with_identifiers(source, mode, |range, name| {
        identifiers.push((range, name.to_owned()));
    })?;
    Ok(identifiers)
}

fn tokenize_with_identifiers(
    source: &str,
    mode: ArithmeticMode,
    mut identifier: impl FnMut(std::ops::Range<usize>, &str),
) -> Result<Vec<Token>, CalcError> {
    if source.len() > MAX_BYTES {
        return Err(CalcError::ParseError("expression exceeds 64 KiB".into()));
    }
    let chars: Vec<char> = source.chars().collect();
    let offsets: Vec<_> = source
        .char_indices()
        .map(|(i, _)| i)
        .chain([source.len()])
        .collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut hyphen_run_end = 0;
    while i < chars.len() {
        let begin = i;
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if tokens.len() == MAX_TOKENS {
            return Err(CalcError::ParseError(
                "expression exceeds 4096 tokens".into(),
            ));
        }
        let token = match ch {
            '+' => Token::Plus,
            '-' => Token::Minus,
            '*' => Token::Star,
            '/' => Token::Slash,
            '(' => Token::LParen,
            ')' => Token::RParen,
            ',' if matches!(mode, ArithmeticMode::Decimal(_)) => Token::Comma,
            '`' => {
                i += 1;
                let mut name = String::new();
                while i < chars.len() && chars[i] != '`' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    if i < chars.len() {
                        name.push(chars[i]);
                        i += 1;
                    }
                }
                if i == chars.len() || name.is_empty() {
                    return Err(CalcError::ParseError(
                        "expected a nonempty, closed backtick reference".into(),
                    ));
                }
                Token::Ident(name)
            }
            '0'..='9' | '.' => {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if chars.get(i) == Some(&'.') {
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if matches!(chars.get(i), Some('e' | 'E')) {
                    i += 1;
                    if matches!(chars.get(i), Some('+' | '-')) {
                        i += 1;
                    }
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let value: String = chars[start..i].iter().collect();
                match mode {
                    ArithmeticMode::LegacyF64 => {
                        let number = value
                            .parse::<f64>()
                            .map_err(|_| CalcError::ParseError("invalid number".into()))?;
                        if !number.is_finite() {
                            return Err(CalcError::ParseError("number must be finite".into()));
                        }
                    }
                    ArithmeticMode::Decimal(_) => {
                        let number = value
                            .parse::<BigDecimal>()
                            .map_err(|_| CalcError::ParseError("invalid decimal".into()))?;
                        bounded_decimal(&number)?;
                    }
                }
                tokens.push(Token::Number(value));
                continue;
            }
            _ if ident_start(ch) => {
                let start = i;
                while i < chars.len() && ident_char(chars[i]) {
                    i += 1;
                }
                // Preserve existing step-1.output syntax. Elsewhere '-' is subtraction;
                // input/output names containing '-' can be quoted with backticks.
                // A subtraction chain without a dot shares this lookahead end.
                // Do not rescan its entire suffix for every subsequent identifier.
                if i >= hyphen_run_end {
                    hyphen_run_end = i;
                    while hyphen_run_end < chars.len()
                        && (ident_char(chars[hyphen_run_end]) || chars[hyphen_run_end] == '-')
                    {
                        hyphen_run_end += 1;
                    }
                }
                let step_end = hyphen_run_end;
                if chars.get(step_end) == Some(&'.')
                    && chars.get(step_end + 1).copied().is_some_and(ident_start)
                {
                    i = step_end + 1;
                    while i < chars.len() && (ident_char(chars[i]) || chars[i] == '.') {
                        i += 1;
                    }
                }
                let name: String = chars[start..i].iter().collect();
                identifier(offsets[start]..offsets[i], &name);
                tokens.push(Token::Ident(name));
                continue;
            }
            _ => {
                return Err(CalcError::ParseError(format!(
                    "unexpected character '{ch}'"
                )))
            }
        };
        if let Token::Ident(name) = &token {
            identifier(offsets[begin]..offsets[i + 1], name);
        }
        tokens.push(token);
        i += 1;
    }
    Ok(tokens)
}

struct Parser {
    decimal: bool,
    tokens: Vec<Token>,
    pos: usize,
    instructions: Vec<Instruction>,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn advance(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        Some(token)
    }

    fn expr(&mut self, depth: usize) -> Result<(), CalcError> {
        self.term(depth)?;
        while let Some(Token::Plus | Token::Minus) = self.peek() {
            let op = if self.advance() == Some(Token::Plus) {
                Binary::Add
            } else {
                Binary::Subtract
            };
            self.term(depth)?;
            self.instructions.push(Instruction::Binary(op));
        }
        Ok(())
    }

    fn term(&mut self, depth: usize) -> Result<(), CalcError> {
        self.factor(depth)?;
        while let Some(Token::Star | Token::Slash) = self.peek() {
            let op = if self.advance() == Some(Token::Star) {
                Binary::Multiply
            } else {
                Binary::Divide
            };
            self.factor(depth)?;
            self.instructions.push(Instruction::Binary(op));
        }
        Ok(())
    }

    fn factor(&mut self, depth: usize) -> Result<(), CalcError> {
        if depth > MAX_DEPTH {
            return Err(CalcError::ParseError(
                "expression may nest at most 64 levels".into(),
            ));
        }
        match self.advance() {
            Some(Token::Plus) => self.factor(depth + 1)?,
            Some(Token::Minus) => {
                self.factor(depth + 1)?;
                self.instructions.push(Instruction::Unary(Unary::Negate));
            }
            Some(Token::Number(value)) => self.instructions.push(Instruction::Number(value)),
            Some(Token::LParen) => {
                self.expr(depth + 1)?;
                self.close_paren()?;
            }
            Some(Token::Ident(name)) => {
                if self.peek() == Some(&Token::LParen) {
                    self.advance();
                    let op = match name.to_ascii_lowercase().as_str() {
                        "floor" => Unary::Floor,
                        "ceil" => Unary::Ceil,
                        "round" => Unary::Round,
                        "abs" => Unary::Abs,
                        _ => {
                            return Err(CalcError::ParseError(format!("unknown function '{name}'")))
                        }
                    };
                    self.expr(depth + 1)?;
                    if self.decimal && op == Unary::Round && self.peek() == Some(&Token::Comma) {
                        self.advance();
                        self.expr(depth + 1)?;
                        self.close_paren()?;
                        self.instructions
                            .push(Instruction::Binary(Binary::RoundScale));
                    } else {
                        self.close_paren()?;
                        self.instructions.push(Instruction::Unary(op));
                    }
                } else {
                    self.instructions.push(Instruction::Variable(name));
                }
            }
            _ => {
                return Err(CalcError::ParseError(
                    "expected a number, reference or '('".into(),
                ))
            }
        }
        Ok(())
    }

    fn close_paren(&mut self) -> Result<(), CalcError> {
        if self.advance() == Some(Token::RParen) {
            Ok(())
        } else {
            Err(CalcError::ParseError("expected ')'".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_spans_preserve_utf8_quoting_and_numeric_boundaries() {
        let source = r"1e2-取数.n + 1e-2-local.n + `本地\-值.n` + floor(balance-1)";
        for mode in [
            ArithmeticMode::LegacyF64,
            ArithmeticMode::Decimal(Default::default()),
        ] {
            let spans = identifier_spans(source, mode).unwrap();
            let names: Vec<_> = spans.iter().map(|(_, name)| name.as_str()).collect();
            assert_eq!(
                names,
                ["取数.n", "local.n", "本地-值.n", "floor", "balance"]
            );
            let spelling: Vec<_> = spans
                .iter()
                .map(|(range, _)| &source[range.clone()])
                .collect();
            assert_eq!(
                spelling,
                ["取数.n", "local.n", r"`本地\-值.n`", "floor", "balance"]
            );
        }
    }

    #[test]
    fn subtraction_lookahead_preserves_step_ids_and_rejects_excess_tokens() {
        let source = format!("{} + step-1.n-1", vec!["a"; 1000].join("-"));
        assert_eq!(
            evaluate_calc(&source, |name| Ok(if name == "a" { 1.0 } else { 50.0 })).unwrap(),
            -949.0
        );
        let over_limit = vec!["a"; 20_000].join("-");
        assert!(identifier_spans(&over_limit, ArithmeticMode::LegacyF64).is_err());
        assert!(Expression::parse(&over_limit).is_err());
    }

    #[test]
    fn arithmetic_references_and_subtraction() {
        let lookup = |name: &str| match name {
            "balance" => Ok(100.0),
            "price" => Ok(8.5),
            "step-1.usdt" => Ok(50.0),
            "risk-factor" => Ok(2.0),
            _ => Err(format!("unknown variable {name}")),
        };
        for (expression, expected) in [
            ("1 + 2 * 3", 7.0),
            ("(1 + 2) * 3", 9.0),
            ("floor((step-1.usdt * 2) / price)", 11.0),
            ("balance-1", 99.0),
            ("step-1.usdt-1", 49.0),
            ("balance - 1.5", 98.5),
            ("balance-1.5", 98.5),
            ("`risk-factor`-1", 1.0),
            ("abs(-2) + ceil(1.1) + round(2.6)", 7.0),
            ("1e2 + .5 - 2.5e-1", 100.25),
        ] {
            assert_eq!(
                evaluate_calc(expression, lookup).unwrap(),
                expected,
                "{expression}"
            );
        }
    }

    #[test]
    fn malformed_and_deep_expressions_return_errors() {
        for expression in [
            "",
            " ",
            "(",
            "floor(",
            "1+",
            "floor()",
            "(1",
            "1 2",
            "unknown(1)",
            "1,2",
            "`unclosed",
            "``",
            ".",
            "1e+",
        ] {
            assert!(Expression::parse(expression).is_err(), "{expression:?}");
        }
        for expression in [
            format!("{}1{}", "(".repeat(1000), ")".repeat(1000)),
            format!("{}1", "-".repeat(1000)),
            "1+".repeat(5000),
        ] {
            assert!(Expression::parse(&expression).is_err());
        }
        let flat = vec!["1"; 1000].join("+");
        assert_eq!(evaluate_calc(&flat, |_| unreachable!()).unwrap(), 1000.0);
    }

    #[test]
    fn nonfinite_values_overflow_and_division_by_zero_fail() {
        for expression in ["1/0", "1e308*2", "1e309", "value", "value*0"] {
            assert!(
                evaluate_calc(expression, |_| Ok(f64::INFINITY)).is_err(),
                "{expression}"
            );
        }
        assert!(evaluate_calc("value", |_| Ok(f64::NAN)).is_err());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithmeticMode {
    LegacyF64,
    Decimal(DecimalContext),
}

/// Decimal operations are exact except division and explicit round. Precision is a
/// maximum significant-digit budget (overflow is an error, never silent rounding).
/// Division rounds directly from the integer quotient/remainder to `division_scale`;
/// no f64 or BigDecimal global/default precision participates. `round(x, scale)`
/// allows scales −1000..=1000; single-argument round uses scale zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecimalContext {
    pub precision: u64,
    pub division_scale: i64,
    pub rounding: RoundingMode,
}
impl Default for DecimalContext {
    fn default() -> Self {
        Self {
            precision: 38,
            division_scale: 18,
            rounding: RoundingMode::HalfEven,
        }
    }
}
impl DecimalContext {
    fn validate(self) -> Result<(), CalcError> {
        if !(1..=1000).contains(&self.precision) || !(0..=1000).contains(&self.division_scale) {
            return Err(CalcError::ParseError(
                "decimal precision must be 1..=1000 and division scale 0..=1000".into(),
            ));
        }
        Ok(())
    }
    fn check(self, value: BigDecimal) -> Result<BigDecimal, CalcError> {
        bounded_decimal(&value)?;
        if value.normalized().digits() > self.precision {
            return Err(CalcError::EvalError("decimal precision exceeded".into()));
        }
        Ok(value)
    }
    fn divide(self, left: BigDecimal, right: BigDecimal) -> Result<BigDecimal, CalcError> {
        if right.is_zero() {
            return Err(CalcError::EvalError("division by zero".into()));
        }
        let (mut numerator, ls) = left.as_bigint_and_exponent();
        let (mut denominator, rs) = right.as_bigint_and_exponent();
        let shift = rs - ls + self.division_scale;
        let ten = BigDecimal::from(10).as_bigint_and_exponent().0;
        if shift >= 0 {
            numerator *= ten.pow(shift as u32);
        } else {
            denominator *= ten.pow((-shift) as u32);
        }
        let negative = numerator.is_negative() != denominator.is_negative();
        numerator = numerator.abs();
        denominator = denominator.abs();
        let mut quotient = &numerator / &denominator;
        let remainder = numerator % &denominator;
        if !remainder.is_zero() {
            let half = (&remainder * 2_u8).cmp(&denominator);
            let increment = match self.rounding {
                RoundingMode::Up => true,
                RoundingMode::Down => false,
                RoundingMode::Ceiling => !negative,
                RoundingMode::Floor => negative,
                RoundingMode::HalfUp => !half.is_lt(),
                RoundingMode::HalfDown => half.is_gt(),
                RoundingMode::HalfEven => {
                    half.is_gt() || (half.is_eq() && !(&quotient % 2_u8).is_zero())
                }
            };
            if increment {
                quotient += 1;
            }
        }
        if negative {
            quotient = -quotient;
        }
        Ok(BigDecimal::new(quotient, self.division_scale))
    }
}
fn bounded_decimal(v: &BigDecimal) -> Result<(), CalcError> {
    if v.digits() > 4096 || v.as_bigint_and_exponent().1.unsigned_abs() > 4096 {
        Err(CalcError::EvalError(
            "decimal magnitude exceeds evaluation budget".into(),
        ))
    } else {
        Ok(())
    }
}
impl Expression {
    pub fn evaluate_decimal(
        &self,
        lookup: impl Fn(&str) -> Result<BigDecimal, String>,
    ) -> Result<BigDecimal, CalcError> {
        let ArithmeticMode::Decimal(context) = self.mode else {
            return Err(CalcError::EvalError(
                "use evaluate for LegacyF64 expressions".into(),
            ));
        };
        let mut stack: Vec<BigDecimal> = Vec::new();
        for instruction in &self.instructions {
            let value = match instruction {
                Instruction::Number(v) => v.parse().expect("validated decimal"),
                Instruction::Variable(name) => lookup(name).map_err(CalcError::EvalError)?,
                Instruction::Unary(op) => {
                    let v = stack.pop().expect("validated operand");
                    match op {
                        Unary::Negate => -v,
                        Unary::Abs => v.abs(),
                        Unary::Floor => v.with_scale_round(0, RoundingMode::Floor),
                        Unary::Ceil => v.with_scale_round(0, RoundingMode::Ceiling),
                        Unary::Round => v.with_scale_round(0, context.rounding),
                    }
                }
                Instruction::Binary(op) => {
                    let right = stack.pop().expect("validated right operand");
                    let left = stack.pop().expect("validated left operand");
                    match op {
                        Binary::Add => left + right,
                        Binary::Subtract => left - right,
                        Binary::Multiply => left * right,
                        Binary::Divide => context.divide(left, right)?,
                        Binary::RoundScale => {
                            let scale = right
                                .to_i64()
                                .filter(|n| right == *n && (-1000..=1000).contains(n))
                                .ok_or_else(|| {
                                    CalcError::EvalError(
                                        "round scale must be an integer in -1000..=1000".into(),
                                    )
                                })?;
                            left.with_scale_round(scale, context.rounding)
                        }
                    }
                }
            };
            stack.push(context.check(value)?);
        }
        Ok(stack.pop().expect("validated expression result"))
    }
}
