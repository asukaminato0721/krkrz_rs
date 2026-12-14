use crate::{
    Argument, BinaryOp, Class, Function, Op, Program, Property, UnaryOp, Value,
    lexer::{Kind, Token, lex_with_preprocessor},
    unsupported,
    value::HashedKey,
    vm::LineCol,
};
use anyhow::{Result, bail, ensure};
use krkrz_core::SourceLocation;
use std::sync::Arc;

#[derive(Clone, Debug)]
enum Expr {
    Constant(Box<Expr>),
    Sequence(Vec<Expr>),
    Value(Value),
    Name(String),
    With,
    ForwardArguments,
    ForwardTail,
    Spread(Box<Expr>),
    Member(Box<Expr>, Box<Expr>),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, String, Box<Expr>),
    Update(Box<Expr>, bool, bool),
    Call(Box<Expr>, Vec<Expr>),
    Construct(Box<Expr>, Vec<Expr>),
    Eval(Box<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    Array(Vec<Expr>),
    Dictionary(Vec<(Expr, Expr)>),
    Function(Box<Function>),
}

struct Loop {
    breaks: Vec<usize>,
    continues: Vec<usize>,
    handlers: usize,
    withs: usize,
    can_continue: bool,
}

struct LexicalScope {
    bindings: Vec<(String, usize)>,
    saved_reg: usize,
}

struct Compiler {
    tokens: Vec<Token>,
    pos: usize,
    program: Program,
    next_reg: usize,
    depth: usize,
    expr_nodes: usize,
    lexical_scopes: Vec<LexicalScope>,
    handlers: usize,
    withs: usize,
    loops: Vec<Loop>,
    unnamed_arguments: usize,
    top_level: bool,
    declarations: Vec<(Op, LineCol)>,
}

impl Compiler {
    fn at(&self) -> SourceLocation {
        self.tokens[self.pos].location.clone()
    }

    fn is(&self, s: &str) -> bool {
        matches!(&self.tokens[self.pos].kind, Kind::Name(n) | Kind::Symbol(n) if n == s)
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.is(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, s: &str) -> Result<()> {
        ensure!(
            self.eat(s),
            "expected {s:?}, found {:?}",
            self.tokens[self.pos].kind
        );
        Ok(())
    }

    fn name(&mut self) -> Result<String> {
        match self.tokens[self.pos].kind.clone() {
            Kind::Name(n) => {
                self.pos += 1;
                Ok(n)
            }
            _ => bail!("expected TJS identifier"),
        }
    }

    fn eof(&self) -> bool {
        self.tokens[self.pos].kind == Kind::Eof
    }

    fn reg(&mut self) -> usize {
        let r = self.next_reg;
        self.next_reg += 1;
        if self.next_reg > self.program.registers {
            self.program.registers = self.next_reg;
        }
        r
    }

    fn resolve_local(&self, name: &str) -> Option<usize> {
        self.lexical_scopes.iter().rev().find_map(|scope| {
            scope
                .bindings
                .iter()
                .rev()
                .find(|(binding_name, _)| binding_name == name)
                .map(|(_, reg)| *reg)
        })
    }

    fn current_scope_local(&self, name: &str) -> Option<usize> {
        self.lexical_scopes.last().and_then(|scope| {
            scope
                .bindings
                .iter()
                .rev()
                .find(|(binding_name, _)| binding_name == name)
                .map(|(_, reg)| *reg)
        })
    }

    fn enter_scope(&mut self) {
        self.lexical_scopes.push(LexicalScope {
            bindings: Vec::new(),
            saved_reg: self.next_reg,
        });
    }

    fn leave_scope(&mut self) {
        if let Some(scope) = self.lexical_scopes.pop() {
            self.next_reg = scope.saved_reg;
        }
    }

    fn with_temp_regs<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let saved = self.next_reg;
        let result = f(self);
        self.next_reg = saved;
        result
    }

    fn check_program_limits(program: &Program) -> Result<()> {
        ensure!(
            program.registers <= 1_000_000 && program.code.len() <= 1_000_000,
            "TJS program exceeds limit"
        );
        Ok(())
    }

    fn emit(&mut self, op: Op, at: &SourceLocation) -> usize {
        let i = self.program.code.len();
        self.program.code.push(op);
        self.program.locations.push(LineCol {
            line: at.line as u32,
            column: at.column as u32,
        });
        i
    }

    fn patch_to(&mut self, i: usize, target: usize) {
        match &mut self.program.code[i] {
            Op::Jump { target: t }
            | Op::JumpUnless { target: t, .. }
            | Op::JumpIf { target: t, .. }
            | Op::Try { target: t, .. } => *t = target,
            _ => unreachable!(),
        }
    }

    fn patch(&mut self, i: usize) {
        self.patch_to(i, self.program.code.len());
    }

    fn is_pure_expr(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Value(_) | Expr::With => true,
            Expr::Name(name) => {
                name == "global" || name == "this" || self.resolve_local(name).is_some()
            }
            Expr::Unary(op, inner) => {
                !matches!(op.as_str(), "delete" | "invalidate" | "*") && self.is_pure_expr(inner)
            }
            Expr::Binary(op, left, right) => {
                op != "instanceof" && self.is_pure_expr(left) && self.is_pure_expr(right)
            }
            _ => false,
        }
    }

    fn function(&mut self, name: String) -> Result<Function> {
        let declaration_at = self.at();
        let mut parameters = vec![];
        let mut rest = None;
        let mut defaults = vec![];
        let mut unnamed_arguments = 0;
        if self.eat("(") && !self.eat(")") {
            let mut parsing_params = true;
            while parsing_params {
                ensure!(parameters.len() < 1024, "too many TJS parameters");
                if self.eat("*") {
                    unnamed_arguments = parameters.len();
                    self.expect(")")?;
                    parsing_params = false;
                } else {
                    let parameter = self.name()?;
                    if self.eat("*") {
                        rest = Some(parameter);
                        self.expect(")")?;
                        parsing_params = false;
                    } else {
                        if self.eat("=") {
                            let at = self.at();
                            defaults.push((parameters.len(), self.expression(0)?, at));
                        }
                        parameters.push(parameter);
                        if self.eat(")") {
                            parsing_params = false;
                        } else {
                            self.expect(",")?;
                        }
                    }
                }
            }
        }
        ensure!(self.is("{"), "expected function body");
        let program = Program::new(Arc::clone(&self.program.storage), parameters.len());
        let parent = std::mem::replace(&mut self.program, program);
        let parent_next_reg = std::mem::replace(&mut self.next_reg, 0);
        let loops = std::mem::take(&mut self.loops);
        let parent_scopes = std::mem::take(&mut self.lexical_scopes);
        let (handlers, withs) = (self.handlers, self.withs);
        self.handlers = 0;
        self.withs = 0;
        let parent_unnamed = std::mem::replace(&mut self.unnamed_arguments, unnamed_arguments);
        let parent_top_level = std::mem::replace(&mut self.top_level, false);
        let result = (|| -> Result<()> {
            self.enter_scope();
            // Reserve registers [0..parameters.len()] so Vm::run copies arguments
            // directly into them at function entry without Op::Parameter instructions.
            for _ in 0..parameters.len() {
                self.reg();
            }
            let mut defaults = defaults.into_iter().peekable();
            for (index, param_name) in parameters.iter().enumerate() {
                if let Some(scope) = self.lexical_scopes.last_mut() {
                    scope.bindings.push((param_name.clone(), index));
                }
                if defaults
                    .peek()
                    .is_some_and(|(parameter, ..)| *parameter == index)
                {
                    let (_, expression, at) = defaults.next().unwrap();
                    self.with_temp_regs(|c| {
                        let input = c.compile_expr(
                            Expr::Binary(
                                "===".into(),
                                Box::new(Expr::Name(param_name.clone())),
                                Box::new(Expr::Value(Value::Void)),
                            ),
                            &at,
                        )?;
                        let end = c.emit(Op::JumpUnless { input, target: 0 }, &at);
                        c.compile_discard(
                            Expr::Assign(
                                Box::new(Expr::Name(param_name.clone())),
                                "=".into(),
                                Box::new(expression),
                            ),
                            &at,
                        )?;
                        c.patch(end);
                        Ok(())
                    })?;
                }
            }
            if let Some(rest_name) = &rest {
                let rest_reg = self.reg();
                self.emit(
                    Op::ParameterRest {
                        out: rest_reg,
                        index: parameters.len(),
                    },
                    &declaration_at,
                );
                if let Some(scope) = self.lexical_scopes.last_mut() {
                    scope.bindings.push((rest_name.clone(), rest_reg));
                }
            }
            self.statement()?;
            self.leave_scope();
            Ok(())
        })();
        let program = std::mem::replace(&mut self.program, parent);
        self.next_reg = parent_next_reg;
        self.loops = loops;
        self.lexical_scopes = parent_scopes;
        self.handlers = handlers;
        self.withs = withs;
        self.unnamed_arguments = parent_unnamed;
        self.top_level = parent_top_level;
        result?;
        Self::check_program_limits(&program)?;
        Ok(Function {
            name,
            parameters,
            rest,
            program,
        })
    }

    fn full_expression(&mut self) -> Result<Expr> {
        let mut items = vec![self.expression(0)?];
        while self.eat(",") {
            ensure!(items.len() < 100_000, "too many comma expressions");
            items.push(self.expression(0)?);
        }
        if items.len() == 1 {
            Ok(items.pop().unwrap())
        } else {
            Ok(Expr::Sequence(items))
        }
    }

    fn expression(&mut self, min: u8) -> Result<Expr> {
        self.depth += 1;
        self.expr_nodes += 1;
        ensure!(
            self.depth <= 128 && self.expr_nodes <= 100_000,
            "TJS expression complexity exceeds limit"
        );
        let constant = self
            .tokens
            .get(self.pos..self.pos + 3)
            .is_some_and(|tokens| {
                matches!(&tokens[0].kind, Kind::Symbol(s) if s == "(")
                    && matches!(&tokens[1].kind, Kind::Name(s) if s == "const")
                    && matches!(&tokens[2].kind, Kind::Symbol(s) if s == ")")
            });
        if constant {
            self.pos += 3;
        }
        let cast = self.tokens.get(self.pos..self.pos + 3).and_then(|tokens| {
            if matches!(&tokens[0].kind, Kind::Symbol(s) if s == "(")
                && matches!(&tokens[2].kind, Kind::Symbol(s) if s == ")")
                && let Kind::Name(name) = &tokens[1].kind
                && ["int", "real", "string"].contains(&name.as_str())
            {
                Some(name.clone())
            } else {
                None
            }
        });
        let mut left = if let Some(cast) = cast {
            self.pos += 3;
            Expr::Unary(cast, Box::new(self.expression(13)?))
        } else if self.eat("(") {
            let e = self.full_expression()?;
            self.expect(")")?;
            e
        } else if self.eat("function") {
            Expr::Function(Box::new(self.function("(anonymous)".into())?))
        } else if self.eat("[") {
            let mut items = vec![];
            let mut done = self.eat("]");
            while !done {
                ensure!(!self.eof(), "unterminated array");
                if self.eat(",") {
                    items.push(Expr::Value(Value::Void));
                    if self.is("]") {
                        items.push(Expr::Value(Value::Void));
                    }
                    done = self.eat("]");
                } else {
                    items.push(self.expression(0)?);
                    if self.eat("]") {
                        done = true;
                    } else {
                        self.expect(",")?;
                        if self.is("]") {
                            items.push(Expr::Value(Value::Void));
                            done = self.eat("]");
                        }
                    }
                }
            }
            Expr::Array(items)
        } else if self.eat("%[") {
            let mut items = vec![];
            // tjs.y permits an empty dictionary list before its first comma.
            self.eat(",");
            let mut done = self.eat("]");
            while !done {
                let key = self.expression(0)?;
                let key = if self.eat(":") {
                    match key {
                        Expr::Name(n) => Expr::Value(Value::string(&n)),
                        e => e,
                    }
                } else {
                    self.expect(",")?;
                    key
                };
                let value = self.expression(0)?;
                items.push((key, value));
                if self.eat("]") {
                    done = true;
                } else {
                    self.expect(",")?;
                    done = self.eat("]");
                }
            }
            Expr::Dictionary(items)
        } else if self.eat(".") {
            Expr::Member(
                Box::new(if self.withs > 0 {
                    Expr::With
                } else {
                    Expr::Name("global".into())
                }),
                Box::new(Expr::Value(Value::string(&self.name()?))),
            )
        } else if self.eat("++") {
            Expr::Update(Box::new(self.expression(13)?), true, true)
        } else if self.eat("--") {
            Expr::Update(Box::new(self.expression(13)?), false, true)
        } else if self.eat("new") {
            let call = self.expression(15)?;
            let Expr::Call(callee, args) = call else {
                bail!("new requires a constructor call")
            };
            Expr::Construct(callee, args)
        } else if [
            "!",
            "~",
            "+",
            "-",
            "typeof",
            "int",
            "real",
            "string",
            "#",
            "$",
            "&",
            "*",
            "delete",
            "isvalid",
            "invalidate",
        ]
        .iter()
        .any(|op| self.is(op))
        {
            let op = match self.tokens[self.pos].kind.clone() {
                Kind::Name(s) | Kind::Symbol(s) => s,
                _ => unreachable!(),
            };
            self.pos += 1;
            Expr::Unary(op, Box::new(self.expression(13)?))
        } else {
            match self.tokens[self.pos].kind.clone() {
                Kind::Regex { pattern, flags } => {
                    self.pos += 1;
                    Expr::Construct(
                        Box::new(Expr::Name("RegExp".into())),
                        vec![
                            Expr::Value(Value::string(&pattern)),
                            Expr::Value(Value::string(&flags)),
                        ],
                    )
                }
                Kind::Literal(v) => {
                    self.pos += 1;
                    Expr::Value(v)
                }
                Kind::Name(n) => {
                    if ["instanceof", "switch", "do", "octet"].contains(&n.as_str()) {
                        return Err(unsupported(format!("unsupported TJS construct {n}")));
                    }
                    self.pos += 1;
                    Expr::Name(n)
                }
                ref token => bail!("unsupported TJS expression token {token:?}"),
            }
        };
        if constant {
            ensure!(
                matches!(left, Expr::Array(_) | Expr::Dictionary(_)),
                "(const) requires an array or dictionary literal"
            );
            left = Expr::Constant(Box::new(left));
        }
        let mut extending = true;
        while extending {
            if self.eat(".") {
                let key = Expr::Value(Value::string(&self.name()?));
                left = Expr::Member(Box::new(left), Box::new(key));
            } else if self.eat("[") {
                let key = self.full_expression()?;
                self.expect("]")?;
                left = Expr::Member(Box::new(left), Box::new(key));
            } else if self.eat("(") {
                let mut args = vec![];
                if !self.eat(")") {
                    let mut more_args = true;
                    while more_args {
                        ensure!(args.len() < 1024, "too many TJS arguments");
                        args.push(if self.eat("...") {
                            Expr::ForwardArguments
                        } else if self.eat("*") {
                            Expr::ForwardTail
                        } else if self.is(",") || self.is(")") {
                            Expr::Value(Value::Void)
                        } else {
                            self.expression(0)?
                        });
                        if self.eat(")") {
                            more_args = false;
                        } else {
                            self.expect(",")?;
                        }
                    }
                }
                left = Expr::Call(Box::new(left), args);
            } else if self.eat("++") {
                left = Expr::Update(Box::new(left), true, false);
            } else if self.eat("--") {
                left = Expr::Update(Box::new(left), false, false);
            } else if self.eat("!") {
                left = Expr::Eval(Box::new(left));
            } else if min <= 13 && self.eat("isvalid") {
                left = Expr::Unary("isvalid".into(), Box::new(left));
            } else if min <= 2 && self.eat("?") {
                let yes = self.expression(0)?;
                self.expect(":")?;
                let no = self.expression(2)?;
                left = Expr::Conditional(Box::new(left), Box::new(yes), Box::new(no));
            } else {
                let op = match self.tokens[self.pos].kind.clone() {
                    Kind::Name(s) if s == "incontextof" || s == "instanceof" => Some(s),
                    Kind::Symbol(s) => Some(s),
                    _ => None,
                };
                if let Some(op) = op {
                    let precedence = match op.as_str() {
                        "=" | "<->" | "+=" | "-=" | "*=" | "/=" | "%=" | "\\=" | "&=" | "|="
                        | "^=" | "<<=" | ">>=" | ">>>=" | "&&=" | "||=" => 1,
                        "||" => 3,
                        "&&" => 4,
                        "|" => 5,
                        "^" => 6,
                        "&" => 7,
                        "==" | "!=" | "===" | "!==" => 8,
                        "<" | ">" | "<=" | ">=" | "instanceof" => 9,
                        "<<" | ">>" | ">>>" => 10,
                        "+" | "-" => 11,
                        "*" | "/" | "%" | "\\" => 12,
                        "incontextof" => 14,
                        _ => 0,
                    };
                    if precedence == 0 || precedence < min {
                        extending = false;
                    } else if op == "*"
                        && matches!(&self.tokens[self.pos + 1].kind, Kind::Symbol(s) if s == "," || s == ")")
                    {
                        self.pos += 1;
                        left = Expr::Spread(Box::new(left));
                        extending = false;
                    } else {
                        self.pos += 1;
                        let right = self.expression(if precedence == 1 || op == "incontextof" {
                            precedence
                        } else {
                            precedence + 1
                        })?;
                        left = if precedence == 1 {
                            Expr::Assign(Box::new(left), op, Box::new(right))
                        } else {
                            Expr::Binary(op, Box::new(left), Box::new(right))
                        };
                    }
                } else {
                    extending = false;
                }
            }
        }
        self.depth -= 1;
        Ok(left)
    }

    fn read(&mut self, e: Expr, optional: bool, at: &SourceLocation) -> Result<usize> {
        self.read_raw(e, optional, false, at)
    }

    fn read_raw(
        &mut self,
        e: Expr,
        optional: bool,
        raw: bool,
        at: &SourceLocation,
    ) -> Result<usize> {
        match e {
            Expr::Name(name) => {
                let out = self.reg();
                if name == "global" {
                    self.emit(Op::LoadGlobal { out }, at);
                } else if name == "this" {
                    self.emit(Op::LoadThis { out }, at);
                } else if name == "super" {
                    self.emit(Op::LoadSuper { out }, at);
                } else if let Some(local_reg) = self.resolve_local(&name) {
                    self.emit(
                        Op::Move {
                            out,
                            input: local_reg,
                        },
                        at,
                    );
                } else {
                    self.emit(
                        Op::Load {
                            out,
                            name: HashedKey::from_str(&name),
                            optional,
                            raw,
                        },
                        at,
                    );
                }
                Ok(out)
            }
            Expr::Member(receiver, key) => {
                let out = self.reg();
                let object = self.compile_expr(*receiver, at)?;
                if let Expr::Value(Value::String(key_str)) = *key {
                    self.emit(
                        Op::GetConst {
                            out,
                            object,
                            key: HashedKey::from_tjs_string(key_str),
                            optional,
                            raw,
                        },
                        at,
                    );
                } else {
                    let key_reg = self.compile_expr(*key, at)?;
                    self.emit(
                        Op::Get {
                            out,
                            object,
                            key: key_reg,
                            optional,
                            raw,
                        },
                        at,
                    );
                }
                Ok(out)
            }
            Expr::Binary(op, left, right) if op == "incontextof" => {
                let out = self.reg();
                let left = self.read_raw(*left, optional, raw, at)?;
                let right = self.compile_expr(*right, at)?;
                self.emit(
                    Op::Binary {
                        out,
                        op: BinaryOp::InContextOf,
                        left,
                        right,
                    },
                    at,
                );
                Ok(out)
            }
            Expr::Sequence(mut items) => {
                let last = items.pop().expect("nonempty comma expression");
                for item in items {
                    self.compile_discard(item, at)?;
                }
                self.read_raw(last, optional, raw, at)
            }
            other => self.compile_expr(other, at),
        }
    }

    fn compile_args(&mut self, args: Vec<Expr>, at: &SourceLocation) -> Result<Vec<Argument>> {
        args.into_iter()
            .map(|e| match e {
                Expr::ForwardArguments => Ok(Argument::Forward),
                Expr::ForwardTail => Ok(Argument::ForwardFrom(self.unnamed_arguments)),
                Expr::Spread(e) => Ok(Argument::Spread(self.compile_expr(*e, at)?)),
                e => Ok(Argument::Value(self.compile_expr(e, at)?)),
            })
            .collect()
    }

    fn compile_discard(&mut self, e: Expr, at: &SourceLocation) -> Result<()> {
        self.with_temp_regs(|c| c.compile_discard_inner(e, at))
    }

    fn compile_discard_inner(&mut self, e: Expr, at: &SourceLocation) -> Result<()> {
        let e = match e {
            Expr::Sequence(items) => {
                for item in items {
                    self.compile_discard(item, at)?;
                }
                return Ok(());
            }
            Expr::Assign(left, op, right) if op == "<->" => {
                // Upstream evaluates both values first, then evaluates each
                // assignment target again. Indexed side effects occur twice.
                let old_left = self.compile_expr(*left.clone(), at)?;
                let old_right = self.compile_expr(*right.clone(), at)?;
                let left = self.target(*left, at)?;
                self.write_target(left, old_right, at);
                let right = self.target(*right, at)?;
                self.write_target(right, old_left, at);
                return Ok(());
            }
            e => e,
        };
        if let Expr::Eval(e) = e {
            let input = self.compile_expr(*e, at)?;
            let out = self.reg();
            self.emit(
                Op::Eval {
                    out,
                    input,
                    result_needed: false,
                },
                at,
            );
        } else {
            let out = self.compile_expr(e, at)?;
            match self.program.code.last_mut() {
                Some(Op::Call {
                    out: call_out,
                    result_needed,
                    ..
                })
                | Some(Op::CallMethod {
                    out: call_out,
                    result_needed,
                    ..
                }) if *call_out == out => {
                    *result_needed = false;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn compile_expr(&mut self, e: Expr, at: &SourceLocation) -> Result<usize> {
        match e {
            Expr::Sequence(mut items) => {
                let last = items.pop().expect("nonempty comma expression");
                for item in items {
                    self.compile_discard(item, at)?;
                }
                return self.compile_expr(last, at);
            }
            Expr::Name(_) | Expr::Member(..) => return self.read(e, false, at),
            Expr::Unary(op, e) if op == "&" => return self.read_raw(*e, false, true, at),
            _ => {}
        }
        let out = self.reg();
        match e {
            Expr::Constant(value) => {
                static NEXT_LITERAL: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                let literal = constant_literal(*value)?;
                literal.validate(0)?;
                let identity = NEXT_LITERAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.emit(
                    Op::ConstantObject {
                        out,
                        identity,
                        literal: Box::new(literal),
                    },
                    at,
                );
            }
            Expr::ForwardArguments | Expr::ForwardTail | Expr::Spread(_) => {
                bail!("argument expansion outside call")
            }
            Expr::Value(value) => {
                self.emit(Op::Constant { out, value }, at);
            }
            Expr::With => {
                self.emit(Op::With { out }, at);
            }
            Expr::Array(items) => {
                let items = items
                    .into_iter()
                    .map(|e| self.compile_expr(e, at))
                    .collect::<Result<_>>()?;
                self.emit(Op::Array { out, items }, at);
            }
            Expr::Dictionary(items) => {
                let items = items
                    .into_iter()
                    .map(|(k, v)| Ok((self.compile_expr(k, at)?, self.compile_expr(v, at)?)))
                    .collect::<Result<_>>()?;
                self.emit(Op::Dictionary { out, items }, at);
            }
            Expr::Function(function) => {
                self.emit(
                    Op::Function {
                        out,
                        function: Arc::new(*function),
                    },
                    at,
                );
            }
            Expr::Assign(target, op, value) => {
                ensure!(op != "<->", "cannot use the result of a swap expression");
                // TJS evaluates the RHS before locating or reading the target.
                // Logical compound assignments are eager as well.
                let input = self.compile_expr(*value, at)?;
                let target = self.target(*target, at)?;
                if op != "=" {
                    let left = self.read_target(&target, at);
                    let bin_op = BinaryOp::parse(op.trim_end_matches('='))?;
                    self.emit(
                        Op::Binary {
                            out,
                            op: bin_op,
                            left,
                            right: input,
                        },
                        at,
                    );
                } else {
                    self.emit(Op::Move { out, input }, at);
                }
                self.write_target(target, out, at);
            }
            Expr::Update(target, increment, prefix) => {
                let target = self.target(*target, at)?;
                let old = self.read_target(&target, at);
                let one = self.compile_expr(Expr::Value(Value::Integer(1)), at)?;
                let new = self.reg();
                self.emit(
                    Op::Binary {
                        out: new,
                        op: if increment {
                            BinaryOp::Add
                        } else {
                            BinaryOp::Sub
                        },
                        left: old,
                        right: one,
                    },
                    at,
                );
                self.write_target(target, new, at);
                self.emit(
                    Op::Move {
                        out,
                        input: if prefix { new } else { old },
                    },
                    at,
                );
            }
            Expr::Unary(op, e) if op == "delete" => match *e {
                Expr::Name(name) => {
                    if self.resolve_local(&name).is_some() {
                        self.emit(Op::DeleteLocalError, at);
                    } else {
                        self.emit(
                            Op::DeleteName {
                                out,
                                name: HashedKey::from_str(&name),
                            },
                            at,
                        );
                    }
                }
                Expr::Member(receiver, key) => {
                    let object = self.compile_expr(*receiver, at)?;
                    let key = self.compile_expr(*key, at)?;
                    self.emit(Op::DeleteMember { out, object, key }, at);
                }
                _ => bail!("delete requires a member or variable"),
            },
            Expr::Unary(op, e) if op == "*" => {
                let input = self.compile_expr(*e, at)?;
                self.emit(Op::ReadProperty { out, input }, at);
            }
            Expr::Unary(op, e) => {
                if op == "typeof"
                    && let Expr::Member(receiver, key) = *e
                {
                    let object = self.compile_expr(*receiver, at)?;
                    let key = self.compile_expr(*key, at)?;
                    self.emit(Op::TypeOfMember { out, object, key }, at);
                    return Ok(out);
                }
                let un_op = UnaryOp::parse(&op)?;
                let input = self.compile_expr(*e, at)?;
                self.emit(
                    Op::Unary {
                        out,
                        op: un_op,
                        input,
                    },
                    at,
                );
            }
            Expr::Binary(op, left, right) if op == "&&" || op == "||" => {
                let left = self.compile_expr(*left, at)?;
                self.emit(Op::ToBool { out, input: left }, at);
                let jump = if op == "||" {
                    self.emit(
                        Op::JumpIf {
                            input: out,
                            target: 0,
                        },
                        at,
                    )
                } else {
                    self.emit(
                        Op::JumpUnless {
                            input: out,
                            target: 0,
                        },
                        at,
                    )
                };
                let right = self.compile_expr(*right, at)?;
                self.emit(Op::ToBool { out, input: right }, at);
                self.patch(jump);
            }
            Expr::Binary(op, left, right) => {
                let bin_op = BinaryOp::parse(&op)?;
                let left = self.compile_expr(*left, at)?;
                let right = self.compile_expr(*right, at)?;
                self.emit(
                    Op::Binary {
                        out,
                        op: bin_op,
                        left,
                        right,
                    },
                    at,
                );
            }
            Expr::Call(callee, args) => {
                if let Expr::Member(receiver, key) = *callee {
                    let pure_args = args.iter().all(|a| self.is_pure_expr(a));
                    if pure_args && let Expr::Value(Value::String(method_name)) = *key {
                        let object = self.compile_expr(*receiver, at)?;
                        let compiled_args = self.compile_args(args, at)?;
                        self.emit(
                            Op::CallMethod {
                                out,
                                object,
                                method: HashedKey::from_tjs_string(method_name),
                                args: compiled_args,
                                result_needed: true,
                            },
                            at,
                        );
                    } else {
                        let object = self.compile_expr(*receiver, at)?;
                        let callee_reg = self.reg();
                        if let Expr::Value(Value::String(key_str)) = *key {
                            self.emit(
                                Op::GetConst {
                                    out: callee_reg,
                                    object,
                                    key: HashedKey::from_tjs_string(key_str),
                                    optional: false,
                                    raw: false,
                                },
                                at,
                            );
                        } else {
                            let key_reg = self.compile_expr(*key, at)?;
                            self.emit(
                                Op::Get {
                                    out: callee_reg,
                                    object,
                                    key: key_reg,
                                    optional: false,
                                    raw: false,
                                },
                                at,
                            );
                        }
                        let compiled_args = self.compile_args(args, at)?;
                        self.emit(
                            Op::Call {
                                out,
                                callee: callee_reg,
                                context: Some(object),
                                args: compiled_args,
                                result_needed: true,
                            },
                            at,
                        );
                    }
                } else {
                    let callee_reg = self.compile_expr(*callee, at)?;
                    let compiled_args = self.compile_args(args, at)?;
                    self.emit(
                        Op::Call {
                            out,
                            callee: callee_reg,
                            context: None,
                            args: compiled_args,
                            result_needed: true,
                        },
                        at,
                    );
                }
            }
            Expr::Construct(callee, args) => {
                let callee = self.compile_expr(*callee, at)?;
                let args = self.compile_args(args, at)?;
                self.emit(Op::Construct { out, callee, args }, at);
            }
            Expr::Eval(e) => {
                let input = self.compile_expr(*e, at)?;
                self.emit(
                    Op::Eval {
                        out,
                        input,
                        result_needed: true,
                    },
                    at,
                );
            }
            Expr::Conditional(test, yes, no) => {
                let test = self.compile_expr(*test, at)?;
                let jump = self.emit(
                    Op::JumpUnless {
                        input: test,
                        target: 0,
                    },
                    at,
                );
                let input = self.compile_expr(*yes, at)?;
                self.emit(Op::Move { out, input }, at);
                let end = self.emit(Op::Jump { target: 0 }, at);
                self.patch(jump);
                let input = self.compile_expr(*no, at)?;
                self.emit(Op::Move { out, input }, at);
                self.patch(end);
            }
            Expr::Sequence(_) | Expr::Name(_) | Expr::Member(..) => unreachable!(),
        }
        Ok(out)
    }

    fn target(&mut self, e: Expr, at: &SourceLocation) -> Result<Target> {
        match e {
            Expr::Name(name) => {
                if let Some(local_reg) = self.resolve_local(&name) {
                    Ok(Target::Local(local_reg))
                } else {
                    Ok(Target::Name(HashedKey::from_str(&name), false))
                }
            }
            Expr::Member(object, key) => {
                let obj_reg = self.compile_expr(*object, at)?;
                if let Expr::Value(Value::String(key_str)) = *key {
                    Ok(Target::MemberConst(
                        obj_reg,
                        HashedKey::from_tjs_string(key_str),
                        false,
                    ))
                } else {
                    Ok(Target::Member(obj_reg, self.compile_expr(*key, at)?, false))
                }
            }
            Expr::Unary(op, value) if op == "&" => match self.target(*value, at)? {
                Target::Local(reg) => Ok(Target::Local(reg)),
                Target::Name(n, _) => Ok(Target::Name(n, true)),
                Target::Member(o, k, _) => Ok(Target::Member(o, k, true)),
                Target::MemberConst(o, k, _) => Ok(Target::MemberConst(o, k, true)),
                Target::Property(_) => bail!("invalid raw property assignment"),
            },
            Expr::Unary(op, value) if op == "*" => {
                Ok(Target::Property(self.compile_expr(*value, at)?))
            }
            _ => bail!("invalid assignment target"),
        }
    }

    fn read_target(&mut self, target: &Target, at: &SourceLocation) -> usize {
        let out = self.reg();
        let op = match target {
            Target::Local(reg) => Op::Move { out, input: *reg },
            Target::Name(name, raw) => Op::Load {
                out,
                name: name.clone(),
                optional: false,
                raw: *raw,
            },
            Target::Member(object, key, raw) => Op::Get {
                out,
                object: *object,
                key: *key,
                optional: false,
                raw: *raw,
            },
            Target::MemberConst(object, key, raw) => Op::GetConst {
                out,
                object: *object,
                key: key.clone(),
                optional: false,
                raw: *raw,
            },
            Target::Property(input) => Op::ReadProperty { out, input: *input },
        };
        self.emit(op, at);
        out
    }

    fn write_target(&mut self, target: Target, input: usize, at: &SourceLocation) {
        let op = match target {
            Target::Local(reg) => Op::Move { out: reg, input },
            Target::Name(name, raw) => Op::Store { name, input, raw },
            Target::Member(object, key, raw) => Op::Set {
                object,
                key,
                input,
                raw,
            },
            Target::MemberConst(object, key, raw) => Op::SetConst {
                object,
                key,
                input,
                raw,
            },
            Target::Property(property) => Op::WriteProperty { property, input },
        };
        self.emit(op, at);
    }

    fn end(&mut self) -> Result<()> {
        ensure!(
            self.eat(";") || self.is("}") || self.eof(),
            "expected semicolon; unsupported TJS statement continuation"
        );
        Ok(())
    }

    fn declare_binding(&mut self, name: String, input: usize, at: &SourceLocation) {
        if self.lexical_scopes.is_empty() {
            self.emit(
                Op::Declare {
                    name: HashedKey::from_str(&name),
                    input,
                },
                at,
            );
        } else if let Some(existing) = self.current_scope_local(&name) {
            self.emit(
                Op::Move {
                    out: existing,
                    input,
                },
                at,
            );
        } else {
            let reg = self.reg();
            self.emit(Op::Move { out: reg, input }, at);
            if let Some(scope) = self.lexical_scopes.last_mut() {
                scope.bindings.push((name, reg));
            }
        }
    }

    fn emit_declaration(
        &mut self,
        name: String,
        bind_context: bool,
        build: impl FnOnce(&mut Self, usize),
        at: &SourceLocation,
    ) {
        if self.top_level {
            let start = self.program.code.len();
            let saved = self.next_reg;
            let out = self.reg();
            build(self, out);
            if bind_context {
                self.bind_top_level_declaration(out, at);
            }
            self.emit(
                Op::Declare {
                    name: HashedKey::from_str(&name),
                    input: out,
                },
                at,
            );
            self.next_reg = saved;
            self.hoist_declaration(start);
        } else {
            let out = self.reg();
            build(self, out);
            self.declare_binding(name, out, at);
        }
    }

    fn variables(&mut self, at: &SourceLocation) -> Result<()> {
        let mut more = true;
        while more {
            let name = self.name()?;
            let e = if self.eat("=") {
                self.expression(0)?
            } else {
                Expr::Value(Value::Void)
            };
            if self.lexical_scopes.is_empty() {
                self.with_temp_regs(|c| {
                    let input = c.compile_expr(e, at)?;
                    c.emit(
                        Op::Declare {
                            name: HashedKey::from_str(&name),
                            input,
                        },
                        at,
                    );
                    Ok(())
                })?;
            } else if let Some(existing) = self.current_scope_local(&name) {
                self.with_temp_regs(|c| {
                    let input = c.compile_expr(e, at)?;
                    c.emit(
                        Op::Move {
                            out: existing,
                            input,
                        },
                        at,
                    );
                    Ok(())
                })?;
            } else {
                // Reserve the local register before compiling `e` so temps used by
                // `e` sit above `local_reg` and are immediately reclaimed, while
                // `name` is not yet visible in scope (matching `var x = x + 1`).
                let local_reg = self.reg();
                self.with_temp_regs(|c| {
                    let input = c.compile_expr(e, at)?;
                    c.emit(
                        Op::Move {
                            out: local_reg,
                            input,
                        },
                        at,
                    );
                    Ok(())
                })?;
                if let Some(scope) = self.lexical_scopes.last_mut() {
                    scope.bindings.push((name, local_reg));
                }
            }
            more = self.eat(",");
        }
        Ok(())
    }

    fn begin_loop(&mut self, can_continue: bool) {
        self.loops.push(Loop {
            breaks: vec![],
            continues: vec![],
            handlers: self.handlers,
            withs: self.withs,
            can_continue,
        });
    }

    fn finish_loop(&mut self, continue_at: usize) {
        let state = self.loops.pop().unwrap();
        for jump in state.breaks {
            self.patch(jump);
        }
        for jump in state.continues {
            self.patch_to(jump, continue_at);
        }
    }

    fn switch(&mut self, at: &SourceLocation) -> Result<()> {
        self.expect("(")?;
        let expression = self.full_expression()?;
        self.expect(")")?;
        let saved = self.next_reg;
        let reference = self.compile_expr(expression, at)?;
        self.expect("{")?;
        self.enter_scope();
        self.begin_loop(false);
        self.enter_scope();
        let mut mismatch = None;
        let mut default = None;
        let mut has_case = false;
        while !self.eat("}") {
            ensure!(!self.eof(), "unterminated switch");
            if self.is("case") || self.is("default") {
                let at = self.at();
                let case = self.eat("case");
                if !case {
                    self.expect("default")?;
                }
                // Each case has its own lexical scope. A fallthrough skips the
                // next comparison, while a mismatch skips the preceding body.
                self.leave_scope();
                let fallthrough = has_case.then(|| self.emit(Op::Jump { target: 0 }, &at));
                if let Some(jump) = mismatch {
                    self.patch(jump);
                }
                if case {
                    let case_saved = self.next_reg;
                    let expression = self.full_expression()?;
                    let right = self.compile_expr(expression, &at)?;
                    let input = self.reg();
                    self.emit(
                        Op::Binary {
                            out: input,
                            op: BinaryOp::Eq,
                            left: reference,
                            right,
                        },
                        &at,
                    );
                    mismatch = Some(self.emit(Op::JumpUnless { input, target: 0 }, &at));
                    self.next_reg = case_saved;
                } else {
                    mismatch = Some(self.emit(Op::Jump { target: 0 }, &at));
                    default = Some(self.program.code.len());
                }
                self.expect(":")?;
                if let Some(jump) = fallthrough {
                    self.patch(jump);
                }
                self.enter_scope();
                has_case = true;
            } else {
                self.statement()?;
            }
        }
        self.leave_scope();
        let end = has_case.then(|| self.emit(Op::Jump { target: 0 }, at));
        if let Some(jump) = mismatch {
            self.patch(jump);
        }
        if let Some(target) = default {
            self.emit(Op::Jump { target }, at);
        }
        if let Some(jump) = end {
            self.patch(jump);
        }
        self.finish_loop(0);
        self.leave_scope();
        self.next_reg = saved;
        Ok(())
    }

    fn statement(&mut self) -> Result<()> {
        self.expr_nodes = 0;
        self.depth += 1;
        ensure!(self.depth <= 128, "TJS statement nesting exceeds limit");
        let result = self.statement_inner();
        self.depth -= 1;
        result
    }

    fn property(&mut self) -> Result<Property> {
        let name = self.name()?;
        self.expect("{")?;
        let (mut getter, mut setter) = (None, None);
        while !self.eat("}") {
            if self.eat("getter") {
                ensure!(getter.is_none(), "duplicate getter");
                getter = Some(self.function(format!("{name}.getter"))?);
            } else if self.eat("setter") {
                ensure!(setter.is_none(), "duplicate setter");
                setter = Some(self.function(format!("{name}.setter"))?);
            } else {
                bail!("expected property getter or setter");
            }
        }
        ensure!(
            getter.as_ref().is_none_or(|f| f.parameters.is_empty()),
            "getter cannot take parameters"
        );
        ensure!(
            setter.as_ref().is_none_or(|f| f.parameters.len() == 1),
            "setter requires one parameter"
        );
        Ok(Property {
            name,
            getter,
            setter,
        })
    }

    fn class(&mut self, at: &SourceLocation) -> Result<()> {
        let name = self.name()?;
        let mut bases = vec![];
        if self.eat("extends") {
            let mut more_bases = true;
            while more_bases {
                let base = self.expression(0)?;
                let program = Program::new(Arc::clone(&self.program.storage), 0);
                let parent = std::mem::replace(&mut self.program, program);
                let parent_next_reg = std::mem::replace(&mut self.next_reg, 0);
                let parent_scopes = std::mem::take(&mut self.lexical_scopes);
                let result = self.compile_expr(base, at);
                if let Ok(input) = result.as_ref() {
                    self.emit(Op::Return { input: *input }, at);
                }
                let program = std::mem::replace(&mut self.program, parent);
                self.next_reg = parent_next_reg;
                self.lexical_scopes = parent_scopes;
                result?;
                Self::check_program_limits(&program)?;
                bases.push(program);
                more_bases = self.eat(",");
            }
        }
        self.expect("{")?;
        let initializer = Program::new(Arc::clone(&self.program.storage), 0);
        let parent = std::mem::replace(&mut self.program, initializer);
        let parent_next_reg = std::mem::replace(&mut self.next_reg, 0);
        let parent_top_level = std::mem::replace(&mut self.top_level, false);
        let loops = std::mem::take(&mut self.loops);
        let parent_scopes = std::mem::take(&mut self.lexical_scopes);
        let (handlers, withs, unnamed) = (self.handlers, self.withs, self.unnamed_arguments);
        self.handlers = 0;
        self.withs = 0;
        self.unnamed_arguments = 0;
        let mut definition = Class {
            name: name.clone(),
            bases,
            methods: vec![],
            properties: vec![],
            initializer: None,
        };
        let result = (|| -> Result<()> {
            while !self.eat("}") {
                ensure!(!self.eof(), "unterminated class body");
                self.expr_nodes = 0;
                if self.eat("function") {
                    let name = self.name()?;
                    definition.methods.push(self.function(name)?);
                } else if self.eat("property") {
                    definition.properties.push(self.property()?);
                } else {
                    // Field declarations and executable class-body statements
                    // run in source order for each new instance.
                    self.statement()?;
                }
            }
            Ok(())
        })();
        self.lexical_scopes = parent_scopes;
        self.handlers = handlers;
        self.withs = withs;
        self.unnamed_arguments = unnamed;
        self.loops = loops;
        self.top_level = parent_top_level;
        self.next_reg = parent_next_reg;
        let initializer = std::mem::replace(&mut self.program, parent);
        result?;
        // TJS resolves `super` through the parent method/property context.
        // A class initializer has no such context; upstream rejects this at
        // compilation, even if the class is never instantiated.
        ensure!(
            !initializer
                .code
                .iter()
                .any(|op| matches!(op, Op::LoadSuper { .. })),
            "super is not available in a class initializer"
        );
        Self::check_program_limits(&initializer)?;
        definition.initializer = Some(initializer);
        self.emit_declaration(
            name,
            false,
            |c, out| {
                c.emit(
                    Op::Class {
                        out,
                        definition: Arc::new(definition),
                    },
                    at,
                );
            },
            at,
        );
        Ok(())
    }

    fn bind_top_level_declaration(&mut self, value: usize, at: &SourceLocation) {
        if self.top_level {
            // Kirikiri emits CHGTHIS for named top-level functions/properties.
            // Their definition context survives storage in another object;
            // anonymous functions and class members follow their own rules.
            let context = self.reg();
            self.emit(Op::LoadThis { out: context }, at);
            self.emit(
                Op::Binary {
                    out: value,
                    op: BinaryOp::InContextOf,
                    left: value,
                    right: context,
                },
                at,
            );
        }
    }

    fn hoist_declaration(&mut self, start: usize) {
        if self.top_level {
            // TJS registers named functions, classes and properties on the
            // storage context, including declarations inside blocks or branches.
            let ops = self.program.code.split_off(start);
            let locs = self.program.locations.split_off(start);
            self.declarations.extend(ops.into_iter().zip(locs));
        }
    }

    fn statement_inner(&mut self) -> Result<()> {
        let at = self.at();
        if self.eat(";") {
            return Ok(());
        }
        if self.eat("{") {
            self.enter_scope();
            while !self.eat("}") {
                ensure!(!self.eof(), "unterminated TJS block");
                self.statement()?;
            }
            self.leave_scope();
            return Ok(());
        }
        if self.eat("class") {
            return self.class(&at);
        }
        if self.eat("property") {
            let definition = self.property()?;
            let name = definition.name.clone();
            self.emit_declaration(
                name,
                true,
                |c, out| {
                    c.emit(
                        Op::Property {
                            out,
                            definition: Arc::new(definition),
                        },
                        &at,
                    );
                },
                &at,
            );
            return Ok(());
        }
        if self.eat("var") || self.eat("const") {
            self.variables(&at)?;
            return self.end();
        }
        if self.eat("function") {
            let name = self.name()?;
            let function = self.function(name.clone())?;
            self.emit_declaration(
                name,
                true,
                |c, out| {
                    c.emit(
                        Op::Function {
                            out,
                            function: Arc::new(function),
                        },
                        &at,
                    );
                },
                &at,
            );
            return Ok(());
        }
        if self.eat("try") {
            let saved = self.next_reg;
            let exception = self.reg();
            let entry = self.emit(
                Op::Try {
                    target: 0,
                    exception,
                },
                &at,
            );
            self.handlers += 1;
            self.statement()?;
            self.handlers -= 1;
            self.emit(Op::EndTry, &at);
            let end = self.emit(Op::Jump { target: 0 }, &at);
            self.expect("catch")?;
            let name = if self.eat("(") {
                if self.eat(")") {
                    None
                } else {
                    let n = self.name()?;
                    self.expect(")")?;
                    Some(n)
                }
            } else {
                None
            };
            self.patch(entry);
            self.enter_scope();
            if let Some(name) = name
                && let Some(scope) = self.lexical_scopes.last_mut()
            {
                scope.bindings.push((name, exception));
            }
            self.statement()?;
            self.leave_scope();
            self.patch(end);
            self.next_reg = saved;
            return Ok(());
        }
        if self.eat("throw") {
            let saved = self.next_reg;
            let e = self.full_expression()?;
            let input = self.compile_expr(e, &at)?;
            self.emit(Op::Throw { input }, &at);
            self.next_reg = saved;
            return self.end();
        }
        if self.eat("with") {
            let saved = self.next_reg;
            self.expect("(")?;
            let e = self.full_expression()?;
            self.expect(")")?;
            let input = self.compile_expr(e, &at)?;
            self.emit(Op::EnterWith { input }, &at);
            self.next_reg = saved;
            self.withs += 1;
            self.statement()?;
            self.withs -= 1;
            self.emit(Op::LeaveWith, &at);
            return Ok(());
        }
        if self.eat("if") {
            let saved = self.next_reg;
            self.expect("(")?;
            let e = self.full_expression()?;
            self.expect(")")?;
            let input = self.compile_expr(e, &at)?;
            let jump = self.emit(Op::JumpUnless { input, target: 0 }, &at);
            self.next_reg = saved;
            self.statement()?;
            if self.eat("else") {
                let end = self.emit(Op::Jump { target: 0 }, &at);
                self.patch(jump);
                self.statement()?;
                self.patch(end);
            } else {
                self.patch(jump);
            }
            return Ok(());
        }
        if self.eat("switch") {
            return self.switch(&at);
        }
        if self.eat("for") {
            self.enter_scope();
            self.expect("(")?;
            if self.eat("var") || self.eat("const") {
                self.variables(&at)?;
            } else if !self.is(";") {
                let e = self.full_expression()?;
                self.compile_discard(e, &at)?;
            }
            self.expect(";")?;
            let top = self.program.code.len();
            let saved = self.next_reg;
            let test = if self.is(";") {
                Expr::Value(Value::Integer(1))
            } else {
                self.full_expression()?
            };
            let input = self.compile_expr(test, &at)?;
            let end = self.emit(Op::JumpUnless { input, target: 0 }, &at);
            self.next_reg = saved;
            self.expect(";")?;
            let step = if self.is(")") {
                None
            } else {
                Some(self.full_expression()?)
            };
            self.expect(")")?;
            self.begin_loop(true);
            self.statement()?;
            let continue_at = self.program.code.len();
            if let Some(step) = step {
                self.compile_discard(step, &at)?;
            }
            self.emit(Op::Jump { target: top }, &at);
            self.patch(end);
            self.finish_loop(continue_at);
            self.leave_scope();
            return Ok(());
        }
        if self.eat("do") {
            let top = self.program.code.len();
            self.begin_loop(true);
            self.statement()?;
            self.expect("while")?;
            self.expect("(")?;
            let continue_at = self.program.code.len();
            let saved = self.next_reg;
            let expression = self.full_expression()?;
            self.expect(")")?;
            let input = self.compile_expr(expression, &at)?;
            let end = self.emit(Op::JumpUnless { input, target: 0 }, &at);
            self.next_reg = saved;
            self.emit(Op::Jump { target: top }, &at);
            self.patch(end);
            self.finish_loop(continue_at);
            return self.end();
        }
        if self.eat("while") {
            let top = self.program.code.len();
            let saved = self.next_reg;
            self.expect("(")?;
            let e = self.full_expression()?;
            self.expect(")")?;
            let input = self.compile_expr(e, &at)?;
            let end = self.emit(Op::JumpUnless { input, target: 0 }, &at);
            self.next_reg = saved;
            self.begin_loop(true);
            self.statement()?;
            self.emit(Op::Jump { target: top }, &at);
            self.patch(end);
            self.finish_loop(top);
            return Ok(());
        }
        if self.is("break") || self.is("continue") {
            let is_break = self.eat("break");
            if !is_break {
                self.expect("continue")?;
            }
            let index = self
                .loops
                .iter()
                .rposition(|state| is_break || state.can_continue)
                .ok_or_else(|| anyhow::anyhow!("control statement outside a loop or switch"))?;
            let state = &self.loops[index];
            if state.handlers != self.handlers || state.withs != self.withs {
                self.emit(
                    Op::Unwind {
                        handlers: state.handlers,
                        withs: state.withs,
                    },
                    &at,
                );
            }
            let jump = self.emit(Op::Jump { target: 0 }, &at);
            let state = &mut self.loops[index];
            if is_break {
                state.breaks.push(jump);
            } else {
                state.continues.push(jump);
            }
            return self.end();
        }
        if self.eat("return") {
            let saved = self.next_reg;
            let e = if self.is(";") || self.is("}") || self.eof() {
                Expr::Value(Value::Void)
            } else {
                self.full_expression()?
            };
            let input = self.compile_expr(e, &at)?;
            self.emit(Op::Return { input }, &at);
            self.next_reg = saved;
            return self.end();
        }
        let e = self.full_expression()?;
        if self.eat("if") {
            let saved = self.next_reg;
            let test = self.full_expression()?;
            let input = self.compile_expr(test, &at)?;
            let end = self.emit(Op::JumpUnless { input, target: 0 }, &at);
            self.next_reg = saved;
            self.compile_discard(e, &at)?;
            self.patch(end);
        } else {
            self.compile_discard(e, &at)?;
        }
        self.end()
    }
}

enum Target {
    Local(usize),
    Name(HashedKey, bool),
    Member(usize, usize, bool),
    MemberConst(usize, HashedKey, bool),
    Property(usize),
}

pub fn compile_with_preprocessor(
    storage: &str,
    source: &str,
    expression: bool,
    state: &mut crate::Preprocessor,
) -> Result<Program> {
    let mut c = Compiler {
        tokens: lex_with_preprocessor(storage, source, state)?,
        pos: 0,
        program: Program::new(Arc::from(storage), 0),
        next_reg: 0,
        depth: 0,
        expr_nodes: 0,
        lexical_scopes: vec![],
        handlers: 0,
        withs: 0,
        loops: vec![],
        unnamed_arguments: 0,
        top_level: true,
        declarations: vec![],
    };
    let result = (|| -> Result<()> {
        if expression {
            let at = c.at();
            // Kirikiri EvalExpression returns void when lexing yields no
            // tokens, including whitespace and comment-only expressions.
            let e = if c.eof() {
                Expr::Value(Value::Void)
            } else {
                c.full_expression()?
            };
            while c.eat(";") {}
            ensure!(c.eof(), "unexpected tokens after TJS expression");
            let input = c.compile_expr(e, &at)?;
            c.emit(Op::Return { input }, &at);
        } else {
            while !c.eof() {
                c.statement()?;
            }
        }
        Ok(())
    })();
    result.map_err(|e| {
        let at = c.at();
        e.context(format!("{}:{}:{}", at.storage, at.line, at.column))
    })?;
    let offset = c.declarations.len();
    if offset > 0 {
        for op in &mut c.program.code {
            match op {
                Op::Jump { target }
                | Op::JumpUnless { target, .. }
                | Op::JumpIf { target, .. }
                | Op::Try { target, .. } => {
                    *target += offset;
                }
                _ => {}
            }
        }
        let mut decl_code = Vec::with_capacity(offset + c.program.code.len());
        let mut decl_locs = Vec::with_capacity(offset + c.program.locations.len());
        for (op, loc) in c.declarations {
            decl_code.push(op);
            decl_locs.push(loc);
        }
        decl_code.append(&mut c.program.code);
        decl_locs.append(&mut c.program.locations);
        c.program.code = decl_code;
        c.program.locations = decl_locs;
    }
    Compiler::check_program_limits(&c.program)?;
    Ok(c.program)
}

pub fn compile(storage: &str, source: &str) -> Result<Program> {
    compile_with_preprocessor(storage, source, false, &mut crate::Preprocessor::default())
}

pub fn compile_expression(storage: &str, source: &str) -> Result<Program> {
    compile_with_preprocessor(storage, source, true, &mut crate::Preprocessor::default())
}

fn constant_literal(expression: Expr) -> Result<crate::Literal> {
    use crate::Literal;
    Ok(match expression {
        Expr::Value(value) => Literal::Value(value),
        Expr::Constant(value) => constant_literal(*value)?,
        Expr::Array(items) => Literal::Array(
            items
                .into_iter()
                .map(constant_literal)
                .collect::<Result<_>>()?,
        ),
        Expr::Dictionary(items) => Literal::Dictionary(
            items
                .into_iter()
                .map(|(key, value)| Ok((constant_literal(key)?, constant_literal(value)?)))
                .collect::<Result<_>>()?,
        ),
        Expr::Unary(op, expression) if op == "+" || op == "-" => {
            let Literal::Value(value) = constant_literal(*expression)? else {
                bail!("non-primitive constant operand");
            };
            Literal::Value(value.unary(&op)?)
        }
        _ => bail!("constant container requires literal values"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vm;
    #[test]
    fn empty_expressions_evaluate_to_void() {
        let mut vm = Vm::default();
        for source in [
            "",
            " \t\r\n",
            "/* empty */",
            "// empty\n",
            "@if(0) ignored @endif",
        ] {
            let program = compile_expression("empty", source).unwrap();
            assert_eq!(
                vm.execute(&program, &mut (), &mut 100).unwrap(),
                Value::Void
            );
        }
        for source in ["(", "1 +", "/* unterminated"] {
            assert!(compile_expression("invalid", source).is_err());
        }
    }

    #[test]
    fn register_execution_and_short_circuit() {
        let p = compile(
            "synthetic.tjs",
            "var x=0; while(x<4){x=x+1;} if(0 && missing()) x=99; return x;",
        )
        .unwrap();
        let mut vm = Vm::default();
        assert_eq!(
            vm.execute(&p, &mut (), &mut 1000).unwrap(),
            Value::Integer(4)
        );
    }

    #[test]
    fn bounded_errors_and_locations() {
        let mut vm = Vm::default();
        let p = compile("loop.tjs", "while(1){}").unwrap();
        assert!(vm.execute(&p, &mut (), &mut 20).is_err());
        for source in ["1/0", "missing"] {
            let err = vm.execute(
                &compile_expression("expr", source).unwrap(),
                &mut (),
                &mut 100,
            );
            if source == "missing" {
                assert!(err.is_err());
            } else {
                assert_eq!(err.unwrap(), Value::Real(f64::INFINITY));
            }
        }
    }

    #[test]
    fn string_method_call_allocates_no_objects_and_array_cow_preserves_snapshots() {
        let mut vm = Vm::default();
        let before = vm.live_objects();
        let p = compile(
            "string-call",
            "function f() { var s = 'abcdef', n = 0; for (var i = 0; i < 50; i++) { n += s.indexOf('cd') + s.substring(1, 2).length; } return n; } return f();",
        )
        .unwrap();
        assert_eq!(
            vm.execute(&p, &mut (), &mut 100_000).unwrap(),
            Value::Integer(200)
        );
        // Only the function object `f` itself was allocated; no temporary Method objects.
        assert_eq!(vm.live_objects(), before + 1);

        let cow = compile(
            "array-cow",
            r#"
            var a = [10, 20];
            Array.tag = 7;
            var b = [30];
            a.add = function(x) { return x * 2; };
            return [typeof a.tag, b.tag, a.add(5), b.add(40), b.count].join(",");
            "#,
        )
        .unwrap();
        assert_eq!(
            vm.execute(&cow, &mut (), &mut 100_000).unwrap(),
            Value::string("undefined,7,10,1,2")
        );
    }

    #[test]
    fn lexical_shadowing_and_eval_cache_soundness() {
        let mut vm = Vm::default();
        let p = compile(
            "shadow",
            r#"
            function f(x = 3) {
                var sum = x;
                {
                    var x = x + 10;
                    sum += x;
                }
                return sum + x;
            }
            return f();
            "#,
        )
        .unwrap();
        assert_eq!(
            vm.execute(&p, &mut (), &mut 10_000).unwrap(),
            Value::Integer(19)
        );

        let eval_prog = compile(
            "eval-cache",
            r#"
            var a = ("1 + 2")!;
            var b = ("1 + 2")!;
            ("@set(flag=1)")!;
            var c = ("@if(flag) 10 @endif")!;
            ("@set(flag=0)")!;
            var d = ("@if(flag) 10 @endif")!;
            return [a, b, c, typeof d].join(",");
            "#,
        )
        .unwrap();
        assert_eq!(
            vm.execute(&eval_prog, &mut (), &mut 10_000).unwrap(),
            Value::string("3,3,10,void")
        );

        let empty_catch = compile(
            "empty-catch",
            "function g() { try { throw 1; } catch {} } g(); try { throw 2; } catch (e) {}",
        )
        .unwrap();
        assert_eq!(
            vm.execute(&empty_catch, &mut (), &mut 10_000).unwrap(),
            Value::Void
        );
    }

    #[test]
    fn instance_cow_template_shares_base_members_and_isolates_mutations() {
        let mut vm = Vm::default();
        vm.register_scripts_ex().unwrap();
        let p = compile(
            "instance-cow",
            r#"
            class Base {
                var baseVal = 10;
                function f() { return baseVal + 1; }
                function g() { return 100; }
                property prop {
                    getter() { return baseVal * 2; }
                    setter(v) { baseVal = v; }
                }
            }
            class Sub extends Base {
                var subVal = 5;
                function g() { return super.g() + subVal; }
            }
            var a = new Base();
            var b = new Base();
            var s = new Sub();
            a.prop = 20;
            delete a.g;
            var keys = Scripts.getObjectKeys(b);
            return [a.f(), b.f(), a.prop, b.prop, typeof a.g, b.g(), s.f(), s.g(), keys.find("f") >= 0].join(",");
            "#,
        )
        .unwrap();
        assert_eq!(
            vm.execute(&p, &mut (), &mut 100_000).unwrap(),
            Value::string("21,11,40,20,undefined,100,11,105,1")
        );
    }
}
