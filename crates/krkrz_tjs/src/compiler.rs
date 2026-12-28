use crate::{
    Argument, BinaryOp, Class, Function, Op, Program, Property, UnaryOp, Value,
    lexer::{Kind, Token, lex_with_preprocessor},
    unsupported,
    value::HashedKey,
    vm::{LineCol, MakeKind, MemberFlags, SpecialReg},
};
use anyhow::{Result, bail, ensure};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnaryExprOp {
    Op(UnaryOp),
    RawRef,
    DerefProp,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinaryExprOp {
    Op(BinaryOp),
    ShortAnd,
    ShortOr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AssignOp {
    Set,
    Swap,
    Compound(BinaryOp),
}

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
    Unary(UnaryExprOp, Box<Expr>),
    Binary(BinaryExprOp, Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, AssignOp, Box<Expr>),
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
    handlers: u32,
    withs: u32,
    can_continue: bool,
}

struct LexicalScope {
    bindings: Vec<(String, u32)>,
    saved_reg: u32,
}

struct FnState {
    program: Program,
    next_reg: u32,
    lexical_scopes: Vec<LexicalScope>,
    handlers: u32,
    withs: u32,
    loops: Vec<Loop>,
    unnamed_arguments: u32,
    top_level: bool,
}

impl FnState {
    fn new(storage: Arc<str>, param_count: usize, unnamed_arguments: u32, top_level: bool) -> Self {
        Self {
            program: Program::new(storage, param_count),
            next_reg: 0,
            lexical_scopes: Vec::new(),
            handlers: 0,
            withs: 0,
            loops: Vec::new(),
            unnamed_arguments,
            top_level,
        }
    }
}

struct Compiler {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
    expr_nodes: usize,
    fn_state: FnState,
    declarations: Vec<(Op, LineCol)>,
}

impl Compiler {
    fn at(&self) -> LineCol {
        self.tokens[self.pos].location
    }

    fn is(&self, s: &str) -> bool {
        match &self.tokens[self.pos].kind {
            Kind::Name(n) => n == s,
            Kind::Symbol(n) => *n == s,
            _ => false,
        }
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

    fn reg(&mut self) -> u32 {
        let r = self.fn_state.next_reg;
        self.fn_state.next_reg += 1;
        if self.fn_state.next_reg as usize > self.fn_state.program.registers {
            self.fn_state.program.registers = self.fn_state.next_reg as usize;
        }
        r
    }

    fn resolve_local(&self, name: &str) -> Option<u32> {
        self.fn_state.lexical_scopes.iter().rev().find_map(|scope| {
            scope
                .bindings
                .iter()
                .rev()
                .find(|(binding_name, _)| binding_name == name)
                .map(|(_, reg)| *reg)
        })
    }

    fn local_reg(&self, expr: &Expr) -> Option<u32> {
        match expr {
            Expr::Name(name) => self.resolve_local(name),
            _ => None,
        }
    }

    fn current_scope_local(&self, name: &str) -> Option<u32> {
        self.fn_state.lexical_scopes.last().and_then(|scope| {
            scope
                .bindings
                .iter()
                .rev()
                .find(|(binding_name, _)| binding_name == name)
                .map(|(_, reg)| *reg)
        })
    }

    fn push_local(&mut self, name: String, reg: u32) {
        if let Some(scope) = self.fn_state.lexical_scopes.last_mut() {
            scope.bindings.push((name, reg));
        }
    }

    fn enter_scope(&mut self) {
        self.fn_state.lexical_scopes.push(LexicalScope {
            bindings: Vec::new(),
            saved_reg: self.fn_state.next_reg,
        });
    }

    fn leave_scope(&mut self) {
        if let Some(scope) = self.fn_state.lexical_scopes.pop() {
            self.fn_state.next_reg = scope.saved_reg;
        }
    }

    fn with_temp_regs<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let saved = self.fn_state.next_reg;
        let result = f(self);
        self.fn_state.next_reg = saved;
        result
    }

    fn compile_subprogram(
        &mut self,
        param_count: usize,
        unnamed_arguments: u32,
        f: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Program> {
        let child = FnState::new(
            Arc::clone(&self.fn_state.program.storage),
            param_count,
            unnamed_arguments,
            false,
        );
        let parent = std::mem::replace(&mut self.fn_state, child);
        let result = f(self);
        let finished = std::mem::replace(&mut self.fn_state, parent);
        result?;
        Self::check_program_limits(&finished.program)?;
        Ok(finished.program)
    }

    fn check_program_limits(program: &Program) -> Result<()> {
        ensure!(
            program.registers <= 1_000_000 && program.code.len() <= 1_000_000,
            "TJS program exceeds limit"
        );
        Ok(())
    }

    fn emit(&mut self, op: Op, at: LineCol) -> usize {
        let i = self.fn_state.program.code.len();
        self.fn_state.program.code.push(op);
        self.fn_state.program.locations.push(at);
        i
    }

    fn emit_jump(&mut self, at: LineCol) -> usize {
        self.emit(Op::Jump { target: 0 }, at)
    }

    fn emit_jump_to(&mut self, target: usize, at: LineCol) -> usize {
        self.emit(
            Op::Jump {
                target: target as u32,
            },
            at,
        )
    }

    fn emit_branch(&mut self, input: u32, when: bool, at: LineCol) -> usize {
        self.emit(
            Op::JumpIf {
                input,
                target: 0,
                when,
            },
            at,
        )
    }

    fn patch_to(&mut self, i: usize, target: usize) {
        *self.fn_state.program.code[i]
            .target_mut()
            .expect("patchable jump op") = target as u32;
    }

    fn patch(&mut self, i: usize) {
        self.patch_to(i, self.fn_state.program.code.len());
    }

    fn is_pure_expr(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Value(_) | Expr::With => true,
            Expr::Name(name) => {
                name == "global" || name == "this" || self.resolve_local(name).is_some()
            }
            Expr::Unary(op, inner) => {
                !matches!(
                    op,
                    UnaryExprOp::Delete
                        | UnaryExprOp::DerefProp
                        | UnaryExprOp::Op(UnaryOp::Invalidate)
                ) && self.is_pure_expr(inner)
            }
            Expr::Binary(op, left, right) => {
                *op != BinaryExprOp::Op(BinaryOp::InstanceOf)
                    && self.is_pure_expr(left)
                    && self.is_pure_expr(right)
            }
            _ => false,
        }
    }

    fn function(&mut self, name: String) -> Result<Function> {
        let declaration_at = self.at();
        let mut parameters = vec![];
        let mut rest = None;
        let mut defaults = vec![];
        let mut unnamed_arguments = 0u32;
        if self.eat("(") && !self.eat(")") {
            let mut parsing_params = true;
            while parsing_params {
                ensure!(parameters.len() < 1024, "too many TJS parameters");
                if self.eat("*") {
                    unnamed_arguments = parameters.len() as u32;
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
        let program = self.compile_subprogram(parameters.len(), unnamed_arguments, |c| {
            c.enter_scope();
            // Reserve registers [0..parameters.len()] so Vm::run copies arguments
            // directly into them at function entry without Op::Parameter instructions.
            for _ in 0..parameters.len() {
                c.reg();
            }
            let mut defaults = defaults.into_iter().peekable();
            for (index, param_name) in parameters.iter().enumerate() {
                c.push_local(param_name.clone(), index as u32);
                if defaults
                    .peek()
                    .is_some_and(|(parameter, ..)| *parameter == index)
                {
                    let (_, expression, at) = defaults.next().unwrap();
                    c.with_temp_regs(|c| {
                        let input = c.compile_expr(
                            Expr::Binary(
                                BinaryExprOp::Op(BinaryOp::StrictEq),
                                Box::new(Expr::Name(param_name.clone())),
                                Box::new(Expr::Value(Value::Void)),
                            ),
                            at,
                        )?;
                        let end = c.emit_branch(input, false, at);
                        c.compile_discard(
                            Expr::Assign(
                                Box::new(Expr::Name(param_name.clone())),
                                AssignOp::Set,
                                Box::new(expression),
                            ),
                            at,
                        )?;
                        c.patch(end);
                        Ok(())
                    })?;
                }
            }
            if let Some(rest_name) = &rest {
                c.fn_state.program.uses_arguments = true;
                let rest_reg = c.reg();
                c.emit(
                    Op::ParameterRest {
                        out: rest_reg,
                        index: parameters.len() as u32,
                    },
                    declaration_at,
                );
                c.push_local(rest_name.clone(), rest_reg);
            }
            c.statement()?;
            c.leave_scope();
            Ok(())
        })?;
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
                tokens[0].kind == Kind::Symbol("(")
                    && matches!(&tokens[1].kind, Kind::Name(s) if s == "const")
                    && tokens[2].kind == Kind::Symbol(")")
            });
        if constant {
            self.pos += 3;
        }
        let cast = self.tokens.get(self.pos..self.pos + 3).and_then(|tokens| {
            if tokens[0].kind == Kind::Symbol("(")
                && tokens[2].kind == Kind::Symbol(")")
                && let Kind::Name(name) = &tokens[1].kind
            {
                match name.as_str() {
                    "int" => Some(UnaryOp::ToInt),
                    "real" => Some(UnaryOp::ToReal),
                    "string" => Some(UnaryOp::ToString),
                    _ => None,
                }
            } else {
                None
            }
        });
        let mut left = if let Some(cast) = cast {
            self.pos += 3;
            Expr::Unary(UnaryExprOp::Op(cast), Box::new(self.expression(13)?))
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
                Box::new(if self.fn_state.withs > 0 {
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
        } else if let Some(unary_op) = match &self.tokens[self.pos].kind {
            Kind::Name(s) => match s.as_str() {
                "delete" => Some(UnaryExprOp::Delete),
                other => UnaryOp::parse(other).ok().map(UnaryExprOp::Op),
            },
            Kind::Symbol(s) => match *s {
                "&" => Some(UnaryExprOp::RawRef),
                "*" => Some(UnaryExprOp::DerefProp),
                other => UnaryOp::parse(other).ok().map(UnaryExprOp::Op),
            },
            _ => None,
        } {
            self.pos += 1;
            Expr::Unary(unary_op, Box::new(self.expression(13)?))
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
                left = Expr::Unary(UnaryExprOp::Op(UnaryOp::IsValid), Box::new(left));
            } else if min <= 2 && self.eat("?") {
                let yes = self.expression(0)?;
                self.expect(":")?;
                let no = self.expression(2)?;
                left = Expr::Conditional(Box::new(left), Box::new(yes), Box::new(no));
            } else {
                enum Infix {
                    Assign(AssignOp),
                    Binary(BinaryExprOp),
                    Star,
                }
                let infix = match &self.tokens[self.pos].kind {
                    Kind::Symbol("=") => Some((1, Infix::Assign(AssignOp::Set))),
                    Kind::Symbol("<->") => Some((1, Infix::Assign(AssignOp::Swap))),
                    Kind::Symbol(s)
                        if s.ends_with('=')
                            && !matches!(*s, "==" | "!=" | "===" | "!==" | "<=" | ">=") =>
                    {
                        BinaryOp::parse(s.trim_end_matches('='))
                            .ok()
                            .map(|b| (1, Infix::Assign(AssignOp::Compound(b))))
                    }
                    Kind::Symbol("||") => Some((3, Infix::Binary(BinaryExprOp::ShortOr))),
                    Kind::Symbol("&&") => Some((4, Infix::Binary(BinaryExprOp::ShortAnd))),
                    Kind::Symbol("*") => Some((12, Infix::Star)),
                    Kind::Symbol(s) => BinaryOp::parse(s)
                        .ok()
                        .map(|b| (binary_precedence(b), Infix::Binary(BinaryExprOp::Op(b)))),
                    Kind::Name(s) => BinaryOp::parse(s)
                        .ok()
                        .filter(|b| matches!(b, BinaryOp::InContextOf | BinaryOp::InstanceOf))
                        .map(|b| (binary_precedence(b), Infix::Binary(BinaryExprOp::Op(b)))),
                    _ => None,
                };
                if let Some((precedence, kind)) = infix {
                    if precedence < min {
                        extending = false;
                    } else if matches!(kind, Infix::Star)
                        && matches!(self.tokens[self.pos + 1].kind, Kind::Symbol("," | ")"))
                    {
                        self.pos += 1;
                        left = Expr::Spread(Box::new(left));
                        extending = false;
                    } else {
                        self.pos += 1;
                        let right_prec = if precedence == 1 || precedence == 14 {
                            precedence
                        } else {
                            precedence + 1
                        };
                        let right = self.expression(right_prec)?;
                        left = match kind {
                            Infix::Assign(op) => Expr::Assign(Box::new(left), op, Box::new(right)),
                            Infix::Binary(op) => Expr::Binary(op, Box::new(left), Box::new(right)),
                            Infix::Star => Expr::Binary(
                                BinaryExprOp::Op(BinaryOp::Mul),
                                Box::new(left),
                                Box::new(right),
                            ),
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

    fn compile_operand(&mut self, e: Expr, preserve: bool, at: LineCol) -> Result<u32> {
        if preserve {
            self.compile_expr(e, at)
        } else {
            self.compile_expr_ref(e, at)
        }
    }

    fn compile_pair(&mut self, a: Expr, b: Expr, at: LineCol) -> Result<(u32, u32)> {
        let a = self.compile_operand(a, !self.is_pure_expr(&b), at)?;
        let b = self.compile_expr_ref(b, at)?;
        Ok((a, b))
    }

    fn compile_sequence_head(&mut self, mut items: Vec<Expr>, at: LineCol) -> Result<Expr> {
        let last = items.pop().expect("nonempty comma expression");
        for item in items {
            self.compile_discard(item, at)?;
        }
        Ok(last)
    }

    fn compile_key(&mut self, key: Expr, at: LineCol) -> Result<(u32, MemberFlags)> {
        if let Expr::Value(Value::String(key_str)) = key {
            let key = self
                .fn_state
                .program
                .add_key(HashedKey::from_tjs_string(key_str));
            Ok((key, MemberFlags::CONST_KEY))
        } else {
            Ok((self.compile_expr_ref(key, at)?, MemberFlags::NONE))
        }
    }

    fn emit_get(
        &mut self,
        out: u32,
        object: u32,
        key: Expr,
        flags: MemberFlags,
        at: LineCol,
    ) -> Result<()> {
        let (key, key_flag) = self.compile_key(key, at)?;
        self.emit(
            Op::Get {
                out,
                object,
                key,
                flags: flags.union(key_flag),
            },
            at,
        );
        Ok(())
    }

    fn read_raw(
        &mut self,
        e: Expr,
        flags: MemberFlags,
        allow_local_ref: bool,
        at: LineCol,
    ) -> Result<u32> {
        match e {
            Expr::Name(name) => {
                if let Some(local_reg) = self.resolve_local(&name) {
                    if allow_local_ref {
                        return Ok(local_reg);
                    }
                    let out = self.reg();
                    self.emit(
                        Op::Move {
                            out,
                            input: local_reg,
                        },
                        at,
                    );
                    return Ok(out);
                }
                let out = self.reg();
                let op = match name.as_str() {
                    "global" => Op::LoadSpecial {
                        out,
                        kind: SpecialReg::Global,
                    },
                    "this" => Op::LoadSpecial {
                        out,
                        kind: SpecialReg::This,
                    },
                    "super" => Op::LoadSpecial {
                        out,
                        kind: SpecialReg::Super,
                    },
                    _ => {
                        let name = self.fn_state.program.add_key(HashedKey::from_str(&name));
                        Op::Load { out, name, flags }
                    }
                };
                self.emit(op, at);
                Ok(out)
            }
            Expr::Member(receiver, key) => {
                let out = self.reg();
                let object = self.compile_operand(*receiver, !self.is_pure_expr(&key), at)?;
                self.emit_get(out, object, *key, flags, at)?;
                Ok(out)
            }
            Expr::Binary(BinaryExprOp::Op(BinaryOp::InContextOf), left, right) => {
                let out = self.reg();
                let pure_right = self.is_pure_expr(&right);
                let left = self.read_raw(*left, flags, pure_right, at)?;
                let right = self.compile_expr_ref(*right, at)?;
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
            Expr::Sequence(items) => {
                let last = self.compile_sequence_head(items, at)?;
                self.read_raw(last, flags, allow_local_ref, at)
            }
            other => self.compile_expr(other, at),
        }
    }

    fn compile_expr_ref(&mut self, e: Expr, at: LineCol) -> Result<u32> {
        match e {
            Expr::Name(_) => self.read_raw(e, MemberFlags::NONE, true, at),
            Expr::Sequence(items) => {
                let last = self.compile_sequence_head(items, at)?;
                self.compile_expr_ref(last, at)
            }
            other => self.compile_expr(other, at),
        }
    }

    fn compile_args(&mut self, args: Vec<Expr>, at: LineCol) -> Result<Vec<Argument>> {
        let mut suffix_pure = vec![true; args.len()];
        for i in (0..args.len().saturating_sub(1)).rev() {
            suffix_pure[i] = suffix_pure[i + 1] && self.is_pure_expr(&args[i + 1]);
        }
        args.into_iter()
            .zip(suffix_pure)
            .map(|(e, pure_after)| match e {
                Expr::ForwardArguments => {
                    self.fn_state.program.uses_arguments = true;
                    Ok(Argument::Forward)
                }
                Expr::ForwardTail => {
                    self.fn_state.program.uses_arguments = true;
                    Ok(Argument::ForwardFrom(self.fn_state.unnamed_arguments))
                }
                Expr::Spread(e) => Ok(Argument::Spread(self.compile_operand(
                    *e,
                    !pure_after,
                    at,
                )?)),
                e => Ok(Argument::Value(self.compile_operand(e, !pure_after, at)?)),
            })
            .collect()
    }

    fn compile_discard(&mut self, e: Expr, at: LineCol) -> Result<()> {
        self.with_temp_regs(|c| c.compile_discard_inner(e, at))
    }

    fn compile_discard_inner(&mut self, e: Expr, at: LineCol) -> Result<()> {
        match e {
            Expr::Sequence(items) => {
                for item in items {
                    self.compile_discard(item, at)?;
                }
            }
            Expr::Assign(left, AssignOp::Swap, right) => {
                // Upstream evaluates both values first, then evaluates each
                // assignment target again. Indexed side effects occur twice.
                let old_left = self.compile_expr(*left.clone(), at)?;
                let old_right = self.compile_expr(*right.clone(), at)?;
                let left = self.target(*left, at)?;
                self.write_target(left, old_right, at);
                let right = self.target(*right, at)?;
                self.write_target(right, old_left, at);
            }
            // Fast paths for direct local variable mutation in statement position.
            Expr::Assign(target, AssignOp::Set, value) if self.local_reg(&target).is_some() => {
                let reg = self.local_reg(&target).unwrap();
                let input = self.compile_expr_ref(*value, at)?;
                if input != reg {
                    self.emit(Op::Move { out: reg, input }, at);
                }
            }
            Expr::Assign(target, AssignOp::Compound(op), value)
                if self.local_reg(&target).is_some() =>
            {
                let reg = self.local_reg(&target).unwrap();
                let right = self.compile_expr_ref(*value, at)?;
                self.emit(
                    Op::Binary {
                        out: reg,
                        op,
                        left: reg,
                        right,
                    },
                    at,
                );
            }
            Expr::Update(target, increment, _) if self.local_reg(&target).is_some() => {
                let reg = self.local_reg(&target).unwrap();
                let right = self.compile_expr(Expr::Value(Value::Integer(1)), at)?;
                let op = if increment {
                    BinaryOp::Add
                } else {
                    BinaryOp::Sub
                };
                self.emit(
                    Op::Binary {
                        out: reg,
                        op,
                        left: reg,
                        right,
                    },
                    at,
                );
            }
            Expr::Eval(e) => {
                let input = self.compile_expr_ref(*e, at)?;
                let out = self.reg();
                self.emit(
                    Op::Eval {
                        out,
                        input,
                        result_needed: false,
                    },
                    at,
                );
            }
            e => {
                let out = self.compile_expr(e, at)?;
                match self.fn_state.program.code.last().copied() {
                    Some(Op::Call { out: o, site, .. }) if o == out => {
                        self.fn_state.program.call_sites[site as usize].result_needed = false;
                    }
                    Some(Op::CallMethod { out: o, site, .. }) if o == out => {
                        self.fn_state.program.method_sites[site as usize].result_needed = false;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn compile_expr(&mut self, e: Expr, at: LineCol) -> Result<u32> {
        match e {
            Expr::Sequence(items) => {
                let last = self.compile_sequence_head(items, at)?;
                return self.compile_expr(last, at);
            }
            Expr::Name(_) | Expr::Member(..) => {
                return self.read_raw(e, MemberFlags::NONE, false, at);
            }
            Expr::Unary(UnaryExprOp::RawRef, e) => {
                return self.read_raw(*e, MemberFlags::RAW, false, at);
            }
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
                let index = self.fn_state.program.add_literal(identity, literal);
                self.emit(
                    Op::Make {
                        out,
                        kind: MakeKind::Literal,
                        index,
                    },
                    at,
                );
            }
            Expr::ForwardArguments | Expr::ForwardTail | Expr::Spread(_) => {
                bail!("argument expansion outside call")
            }
            Expr::Value(value) => {
                let constant = self.fn_state.program.add_constant(value);
                self.emit(Op::Constant { out, constant }, at);
            }
            Expr::With => {
                self.emit(
                    Op::LoadSpecial {
                        out,
                        kind: SpecialReg::With,
                    },
                    at,
                );
            }
            Expr::Array(items) => {
                let items: Vec<u32> = items
                    .into_iter()
                    .map(|e| self.compile_expr(e, at))
                    .collect::<Result<_>>()?;
                let (start, len) = self.fn_state.program.add_reg_items(&items);
                self.emit(Op::Array { out, start, len }, at);
            }
            Expr::Dictionary(items) => {
                let items: Vec<(u32, u32)> = items
                    .into_iter()
                    .map(|(k, v)| Ok((self.compile_expr(k, at)?, self.compile_expr(v, at)?)))
                    .collect::<Result<_>>()?;
                let (start, len) = self.fn_state.program.add_dict_pairs(&items);
                self.emit(Op::Dictionary { out, start, len }, at);
            }
            Expr::Function(function) => {
                let index = self.fn_state.program.add_function(*function);
                self.emit(
                    Op::Make {
                        out,
                        kind: MakeKind::Function,
                        index,
                    },
                    at,
                );
            }
            Expr::Assign(target, op, value) => {
                ensure!(
                    op != AssignOp::Swap,
                    "cannot use the result of a swap expression"
                );
                // TJS evaluates the RHS before locating or reading the target.
                // Logical compound assignments are eager as well.
                let input = self.compile_expr(*value, at)?;
                let target = self.target(*target, at)?;
                match op {
                    AssignOp::Set => self.emit(Op::Move { out, input }, at),
                    AssignOp::Compound(op) => {
                        let left = self.read_target(&target, at);
                        self.emit(
                            Op::Binary {
                                out,
                                op,
                                left,
                                right: input,
                            },
                            at,
                        )
                    }
                    AssignOp::Swap => unreachable!(),
                };
                self.write_target(target, out, at);
            }
            Expr::Update(target, increment, prefix) => {
                let target = self.target(*target, at)?;
                let old = self.read_target(&target, at);
                let one = self.compile_expr(Expr::Value(Value::Integer(1)), at)?;
                let new = self.reg();
                let op = if increment {
                    BinaryOp::Add
                } else {
                    BinaryOp::Sub
                };
                self.emit(
                    Op::Binary {
                        out: new,
                        op,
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
            Expr::Unary(UnaryExprOp::Delete, e) => match *e {
                Expr::Name(name) => {
                    if self.resolve_local(&name).is_some() {
                        self.emit(Op::DeleteLocalError, at);
                    } else {
                        let name = self.fn_state.program.add_key(HashedKey::from_str(&name));
                        self.emit(Op::DeleteName { out, name }, at);
                    }
                }
                Expr::Member(receiver, key) => {
                    let (object, key) = self.compile_pair(*receiver, *key, at)?;
                    self.emit(Op::DeleteMember { out, object, key }, at);
                }
                _ => bail!("delete requires a member or variable"),
            },
            Expr::Unary(UnaryExprOp::DerefProp, e) => {
                let input = self.compile_expr_ref(*e, at)?;
                self.emit(Op::ReadProperty { out, input }, at);
            }
            Expr::Unary(UnaryExprOp::Op(op), e) => {
                if op == UnaryOp::TypeOf
                    && let Expr::Member(receiver, key) = *e
                {
                    let (object, key) = self.compile_pair(*receiver, *key, at)?;
                    self.emit(Op::TypeOfMember { out, object, key }, at);
                    return Ok(out);
                }
                let input = self.compile_expr_ref(*e, at)?;
                self.emit(Op::Unary { out, op, input }, at);
            }
            Expr::Unary(UnaryExprOp::RawRef, _) => unreachable!(),
            Expr::Binary(op @ (BinaryExprOp::ShortAnd | BinaryExprOp::ShortOr), left, right) => {
                let left = self.compile_expr_ref(*left, at)?;
                self.emit(Op::ToBool { out, input: left }, at);
                let jump = self.emit_branch(out, op == BinaryExprOp::ShortOr, at);
                let right = self.compile_expr_ref(*right, at)?;
                self.emit(Op::ToBool { out, input: right }, at);
                self.patch(jump);
            }
            Expr::Binary(BinaryExprOp::Op(op), left, right) => {
                let (left, right) = self.compile_pair(*left, *right, at)?;
                self.emit(
                    Op::Binary {
                        out,
                        op,
                        left,
                        right,
                    },
                    at,
                );
            }
            Expr::Call(callee, args) => {
                let pure_args = args.iter().all(|a| self.is_pure_expr(a));
                if let Expr::Member(receiver, key) = *callee {
                    if pure_args && let Expr::Value(Value::String(method_name)) = *key {
                        let object = self.compile_expr_ref(*receiver, at)?;
                        let compiled_args = self.compile_args(args, at)?;
                        let site = self.fn_state.program.add_method_site(
                            HashedKey::from_tjs_string(method_name),
                            &compiled_args,
                            true,
                        );
                        self.emit(Op::CallMethod { out, object, site }, at);
                    } else {
                        let preserve = !(pure_args && self.is_pure_expr(&key));
                        let object = self.compile_operand(*receiver, preserve, at)?;
                        let callee = self.reg();
                        self.emit_get(callee, object, *key, MemberFlags::NONE, at)?;
                        let compiled_args = self.compile_args(args, at)?;
                        let site =
                            self.fn_state
                                .program
                                .add_call_site(Some(object), &compiled_args, true);
                        self.emit(Op::Call { out, callee, site }, at);
                    }
                } else {
                    let callee = self.compile_operand(*callee, !pure_args, at)?;
                    let compiled_args = self.compile_args(args, at)?;
                    let site = self
                        .fn_state
                        .program
                        .add_call_site(None, &compiled_args, true);
                    self.emit(Op::Call { out, callee, site }, at);
                }
            }
            Expr::Construct(callee, args) => {
                let callee = self.compile_expr(*callee, at)?;
                let args = self.compile_args(args, at)?;
                let (args_start, args_len) = self.fn_state.program.add_args(&args);
                self.emit(
                    Op::Construct {
                        out,
                        callee,
                        args_start,
                        args_len,
                    },
                    at,
                );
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
                let jump = self.emit_branch(test, false, at);
                let input = self.compile_expr(*yes, at)?;
                self.emit(Op::Move { out, input }, at);
                let end = self.emit_jump(at);
                self.patch(jump);
                let input = self.compile_expr(*no, at)?;
                self.emit(Op::Move { out, input }, at);
                self.patch(end);
            }
            Expr::Sequence(_) | Expr::Name(_) | Expr::Member(..) => unreachable!(),
        }
        Ok(out)
    }

    fn target(&mut self, e: Expr, at: LineCol) -> Result<Target> {
        match e {
            Expr::Name(name) => match self.resolve_local(&name) {
                Some(reg) => Ok(Target::Local(reg)),
                None => Ok(Target::Name(
                    self.fn_state.program.add_key(HashedKey::from_str(&name)),
                    MemberFlags::NONE,
                )),
            },
            Expr::Member(object, key) => {
                let object = self.compile_expr(*object, at)?;
                let (key, flags) = self.compile_key(*key, at)?;
                Ok(Target::Member { object, key, flags })
            }
            Expr::Unary(UnaryExprOp::RawRef, value) => match self.target(*value, at)? {
                Target::Local(reg) => Ok(Target::Local(reg)),
                Target::Name(n, f) => Ok(Target::Name(n, f.with_raw())),
                Target::Member { object, key, flags } => Ok(Target::Member {
                    object,
                    key,
                    flags: flags.with_raw(),
                }),
                Target::Property(_) => bail!("invalid raw property assignment"),
            },
            Expr::Unary(UnaryExprOp::DerefProp, value) => {
                Ok(Target::Property(self.compile_expr(*value, at)?))
            }
            _ => bail!("invalid assignment target"),
        }
    }

    fn read_target(&mut self, target: &Target, at: LineCol) -> u32 {
        let out = self.reg();
        let op = match *target {
            Target::Local(input) => Op::Move { out, input },
            Target::Name(name, flags) => Op::Load { out, name, flags },
            Target::Member { object, key, flags } => Op::Get {
                out,
                object,
                key,
                flags,
            },
            Target::Property(input) => Op::ReadProperty { out, input },
        };
        self.emit(op, at);
        out
    }

    fn write_target(&mut self, target: Target, input: u32, at: LineCol) {
        let op = match target {
            Target::Local(out) => Op::Move { out, input },
            Target::Name(name, flags) => Op::Store { name, input, flags },
            Target::Member { object, key, flags } => Op::Set {
                object,
                key,
                input,
                flags,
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

    fn declare_binding(&mut self, name: String, input: u32, at: LineCol) {
        if self.fn_state.lexical_scopes.is_empty() {
            let name = self.fn_state.program.add_key(HashedKey::from_str(&name));
            self.emit(Op::Declare { name, input }, at);
        } else if let Some(out) = self.current_scope_local(&name) {
            self.emit(Op::Move { out, input }, at);
        } else {
            let out = self.reg();
            self.emit(Op::Move { out, input }, at);
            self.push_local(name, out);
        }
    }

    fn emit_declaration(
        &mut self,
        name: String,
        bind_context: bool,
        build: impl FnOnce(&mut Self, u32),
        at: LineCol,
    ) {
        if self.fn_state.top_level {
            let start = self.fn_state.program.code.len();
            let saved = self.fn_state.next_reg;
            let out = self.reg();
            build(self, out);
            if bind_context {
                // Kirikiri emits CHGTHIS for named top-level functions/properties.
                // Their definition context survives storage in another object.
                let right = self.reg();
                self.emit(
                    Op::LoadSpecial {
                        out: right,
                        kind: SpecialReg::This,
                    },
                    at,
                );
                self.emit(
                    Op::Binary {
                        out,
                        op: BinaryOp::InContextOf,
                        left: out,
                        right,
                    },
                    at,
                );
            }
            let name = self.fn_state.program.add_key(HashedKey::from_str(&name));
            self.emit(Op::Declare { name, input: out }, at);
            self.fn_state.next_reg = saved;
            // TJS registers named functions, classes and properties on the
            // storage context, including declarations inside blocks or branches.
            let ops = self.fn_state.program.code.split_off(start);
            let locs = self.fn_state.program.locations.split_off(start);
            self.declarations.extend(ops.into_iter().zip(locs));
        } else {
            let out = self.reg();
            build(self, out);
            self.declare_binding(name, out, at);
        }
    }

    fn variables(&mut self, at: LineCol) -> Result<()> {
        let mut more = true;
        while more {
            let name = self.name()?;
            let e = if self.eat("=") {
                self.expression(0)?
            } else {
                Expr::Value(Value::Void)
            };
            // Reserve the local register before compiling `e` (when introducing a new
            // binding) so temps sit above `local_reg` and are immediately reclaimed,
            // while `name` is not yet visible in scope (matching `var x = x + 1`).
            let new_local = (!self.fn_state.lexical_scopes.is_empty()
                && self.current_scope_local(&name).is_none())
            .then(|| self.reg());
            self.with_temp_regs(|c| {
                let input = c.compile_expr_ref(e, at)?;
                if let Some(out) = new_local {
                    c.emit(Op::Move { out, input }, at);
                } else {
                    c.declare_binding(name.clone(), input, at);
                }
                Ok(())
            })?;
            if let Some(local_reg) = new_local {
                self.push_local(name, local_reg);
            }
            more = self.eat(",");
        }
        Ok(())
    }

    fn begin_loop(&mut self, can_continue: bool) {
        self.fn_state.loops.push(Loop {
            breaks: vec![],
            continues: vec![],
            handlers: self.fn_state.handlers,
            withs: self.fn_state.withs,
            can_continue,
        });
    }

    fn finish_loop(&mut self, continue_at: usize) {
        let state = self.fn_state.loops.pop().unwrap();
        for jump in state.breaks {
            self.patch(jump);
        }
        for jump in state.continues {
            self.patch_to(jump, continue_at);
        }
    }

    fn parse_paren_expr(&mut self) -> Result<Expr> {
        self.expect("(")?;
        let expr = self.full_expression()?;
        self.expect(")")?;
        Ok(expr)
    }

    fn emit_branch_unless(&mut self, expr: Expr, at: LineCol) -> Result<usize> {
        self.with_temp_regs(|c| {
            let input = c.compile_expr_ref(expr, at)?;
            Ok(c.emit_branch(input, false, at))
        })
    }

    fn switch(&mut self, at: LineCol) -> Result<()> {
        let expression = self.parse_paren_expr()?;
        let saved = self.fn_state.next_reg;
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
                let fallthrough = has_case.then(|| self.emit_jump(at));
                if let Some(jump) = mismatch {
                    self.patch(jump);
                }
                if case {
                    let expression = self.full_expression()?;
                    mismatch = Some(self.with_temp_regs(|c| {
                        let right = c.compile_expr_ref(expression, at)?;
                        let input = c.reg();
                        c.emit(
                            Op::Binary {
                                out: input,
                                op: BinaryOp::Eq,
                                left: reference,
                                right,
                            },
                            at,
                        );
                        Ok(c.emit_branch(input, false, at))
                    })?);
                } else {
                    mismatch = Some(self.emit_jump(at));
                    default = Some(self.fn_state.program.code.len());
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
        let end = has_case.then(|| self.emit_jump(at));
        if let Some(jump) = mismatch {
            self.patch(jump);
        }
        if let Some(target) = default {
            self.emit_jump_to(target, at);
        }
        if let Some(jump) = end {
            self.patch(jump);
        }
        self.finish_loop(0);
        self.leave_scope();
        self.fn_state.next_reg = saved;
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

    fn class(&mut self, at: LineCol) -> Result<()> {
        let name = self.name()?;
        let mut bases = vec![];
        if self.eat("extends") {
            let mut more_bases = true;
            while more_bases {
                let base = self.expression(0)?;
                let program = self.compile_subprogram(0, 0, |c| {
                    let input = c.compile_expr(base, at)?;
                    c.emit(Op::Return { input }, at);
                    Ok(())
                })?;
                bases.push(program);
                more_bases = self.eat(",");
            }
        }
        self.expect("{")?;
        let mut definition = Class {
            name: name.clone(),
            bases,
            methods: vec![],
            properties: vec![],
            initializer: None,
        };
        let initializer = self.compile_subprogram(0, 0, |c| {
            while !c.eat("}") {
                ensure!(!c.eof(), "unterminated class body");
                c.expr_nodes = 0;
                if c.eat("function") {
                    let name = c.name()?;
                    definition.methods.push(c.function(name)?);
                } else if c.eat("property") {
                    definition.properties.push(c.property()?);
                } else {
                    // Field declarations and executable class-body statements
                    // run in source order for each new instance.
                    c.statement()?;
                }
            }
            Ok(())
        })?;
        // TJS resolves `super` through the parent method/property context.
        // A class initializer has no such context; upstream rejects this at
        // compilation, even if the class is never instantiated.
        ensure!(
            !initializer.code.iter().any(|op| matches!(
                op,
                Op::LoadSpecial {
                    kind: SpecialReg::Super,
                    ..
                }
            )),
            "super is not available in a class initializer"
        );
        definition.initializer = Some(initializer);
        self.emit_declaration(
            name,
            false,
            |c, out| {
                let index = c.fn_state.program.add_class(definition);
                c.emit(
                    Op::Make {
                        out,
                        kind: MakeKind::Class,
                        index,
                    },
                    at,
                );
            },
            at,
        );
        Ok(())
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
            return self.class(at);
        }
        if self.eat("property") {
            let definition = self.property()?;
            let name = definition.name.clone();
            self.emit_declaration(
                name,
                true,
                |c, out| {
                    let index = c.fn_state.program.add_property(definition);
                    c.emit(
                        Op::Make {
                            out,
                            kind: MakeKind::Property,
                            index,
                        },
                        at,
                    );
                },
                at,
            );
            return Ok(());
        }
        if self.eat("var") || self.eat("const") {
            self.variables(at)?;
            return self.end();
        }
        if self.eat("function") {
            let name = self.name()?;
            let function = self.function(name.clone())?;
            self.emit_declaration(
                name,
                true,
                |c, out| {
                    let index = c.fn_state.program.add_function(function);
                    c.emit(
                        Op::Make {
                            out,
                            kind: MakeKind::Function,
                            index,
                        },
                        at,
                    );
                },
                at,
            );
            return Ok(());
        }
        if self.eat("try") {
            return self.with_temp_regs(|c| {
                let exception = c.reg();
                let entry = c.emit(
                    Op::Try {
                        target: 0,
                        exception,
                    },
                    at,
                );
                c.fn_state.handlers += 1;
                c.statement()?;
                c.fn_state.handlers -= 1;
                c.emit(Op::EndTry, at);
                let end = c.emit_jump(at);
                c.expect("catch")?;
                let name = if c.eat("(") && !c.eat(")") {
                    let n = c.name()?;
                    c.expect(")")?;
                    Some(n)
                } else {
                    None
                };
                c.patch(entry);
                c.enter_scope();
                if let Some(name) = name {
                    c.push_local(name, exception);
                }
                c.statement()?;
                c.leave_scope();
                c.patch(end);
                Ok(())
            });
        }
        if self.eat("throw") {
            self.with_temp_regs(|c| {
                let e = c.full_expression()?;
                let input = c.compile_expr_ref(e, at)?;
                c.emit(Op::Throw { input }, at);
                Ok(())
            })?;
            return self.end();
        }
        if self.eat("with") {
            let e = self.parse_paren_expr()?;
            self.with_temp_regs(|c| {
                let input = c.compile_expr_ref(e, at)?;
                c.emit(Op::EnterWith { input }, at);
                Ok(())
            })?;
            self.fn_state.withs += 1;
            self.statement()?;
            self.fn_state.withs -= 1;
            self.emit(Op::LeaveWith, at);
            return Ok(());
        }
        if self.eat("if") {
            let cond = self.parse_paren_expr()?;
            let jump = self.emit_branch_unless(cond, at)?;
            self.statement()?;
            if self.eat("else") {
                let end = self.emit_jump(at);
                self.patch(jump);
                self.statement()?;
                self.patch(end);
            } else {
                self.patch(jump);
            }
            return Ok(());
        }
        if self.eat("switch") {
            return self.switch(at);
        }
        if self.eat("for") {
            self.enter_scope();
            self.expect("(")?;
            if self.eat("var") || self.eat("const") {
                self.variables(at)?;
            } else if !self.is(";") {
                let e = self.full_expression()?;
                self.compile_discard(e, at)?;
            }
            self.expect(";")?;
            let top = self.fn_state.program.code.len();
            let test = if self.is(";") {
                Expr::Value(Value::Integer(1))
            } else {
                self.full_expression()?
            };
            let end = self.emit_branch_unless(test, at)?;
            self.expect(";")?;
            let step = (!self.is(")"))
                .then(|| self.full_expression())
                .transpose()?;
            self.expect(")")?;
            self.begin_loop(true);
            self.statement()?;
            let continue_at = self.fn_state.program.code.len();
            if let Some(step) = step {
                self.compile_discard(step, at)?;
            }
            self.emit_jump_to(top, at);
            self.patch(end);
            self.finish_loop(continue_at);
            self.leave_scope();
            return Ok(());
        }
        if self.eat("do") {
            let top = self.fn_state.program.code.len();
            self.begin_loop(true);
            self.statement()?;
            self.expect("while")?;
            let continue_at = self.fn_state.program.code.len();
            let expression = self.parse_paren_expr()?;
            let end = self.emit_branch_unless(expression, at)?;
            self.emit_jump_to(top, at);
            self.patch(end);
            self.finish_loop(continue_at);
            return self.end();
        }
        if self.eat("while") {
            let top = self.fn_state.program.code.len();
            let cond = self.parse_paren_expr()?;
            let end = self.emit_branch_unless(cond, at)?;
            self.begin_loop(true);
            self.statement()?;
            self.emit_jump_to(top, at);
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
                .fn_state
                .loops
                .iter()
                .rposition(|state| is_break || state.can_continue)
                .ok_or_else(|| anyhow::anyhow!("control statement outside a loop or switch"))?;
            let (handlers, withs) = {
                let s = &self.fn_state.loops[index];
                (s.handlers, s.withs)
            };
            if handlers != self.fn_state.handlers || withs != self.fn_state.withs {
                self.emit(Op::Unwind { handlers, withs }, at);
            }
            let jump = self.emit_jump(at);
            let state = &mut self.fn_state.loops[index];
            if is_break {
                state.breaks.push(jump);
            } else {
                state.continues.push(jump);
            }
            return self.end();
        }
        if self.eat("return") {
            self.with_temp_regs(|c| {
                let e = if c.is(";") || c.is("}") || c.eof() {
                    Expr::Value(Value::Void)
                } else {
                    c.full_expression()?
                };
                let input = c.compile_expr_ref(e, at)?;
                c.emit(Op::Return { input }, at);
                Ok(())
            })?;
            return self.end();
        }
        let e = self.full_expression()?;
        if self.eat("if") {
            let test = self.full_expression()?;
            let end = self.emit_branch_unless(test, at)?;
            self.compile_discard(e, at)?;
            self.patch(end);
        } else {
            self.compile_discard(e, at)?;
        }
        self.end()
    }
}

fn binary_precedence(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::LogicalOr => 3,
        BinaryOp::LogicalAnd => 4,
        BinaryOp::BitOr => 5,
        BinaryOp::BitXor => 6,
        BinaryOp::BitAnd => 7,
        BinaryOp::Eq | BinaryOp::Ne | BinaryOp::StrictEq | BinaryOp::StrictNe => 8,
        BinaryOp::Lt | BinaryOp::Gt | BinaryOp::Le | BinaryOp::Ge | BinaryOp::InstanceOf => 9,
        BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr => 10,
        BinaryOp::Add | BinaryOp::Sub => 11,
        BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem | BinaryOp::IntDiv => 12,
        BinaryOp::InContextOf => 14,
    }
}

#[derive(Clone, Copy)]
enum Target {
    Local(u32),
    Name(u32, MemberFlags),
    Member {
        object: u32,
        key: u32,
        flags: MemberFlags,
    },
    Property(u32),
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
        depth: 0,
        expr_nodes: 0,
        fn_state: FnState::new(Arc::from(storage), 0, 0, true),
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
            let input = c.compile_expr_ref(e, at)?;
            c.emit(Op::Return { input }, at);
        } else {
            while !c.eof() {
                c.statement()?;
            }
        }
        Ok(())
    })();
    result.map_err(|e| {
        let at = c.at();
        e.context(format!(
            "{}:{}:{}",
            c.fn_state.program.storage, at.line, at.column
        ))
    })?;
    let mut program = c.fn_state.program;
    let offset = c.declarations.len() as u32;
    if offset > 0 {
        for op in &mut program.code {
            if let Some(target) = op.target_mut() {
                *target += offset;
            }
        }
        let (mut decl_code, mut decl_locs): (Vec<_>, Vec<_>) = c.declarations.into_iter().unzip();
        decl_code.append(&mut program.code);
        decl_locs.append(&mut program.locations);
        program.code = decl_code;
        program.locations = decl_locs;
    }
    Compiler::check_program_limits(&program)?;
    Ok(program)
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
        Expr::Unary(UnaryExprOp::Op(op @ (UnaryOp::Plus | UnaryOp::Neg)), expression) => {
            let Literal::Value(value) = constant_literal(*expression)? else {
                bail!("non-primitive constant operand");
            };
            Literal::Value(value.unary_op(op)?)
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
