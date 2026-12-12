use crate::{
    Class, Value, Vm,
    object::{BuiltinFn, MathOp},
};
use anyhow::{Result, ensure};
use std::{f64::consts, sync::Arc};

impl Vm {
    pub(crate) fn register_math(&mut self) -> Result<()> {
        let math = self.define_class(Arc::new(Class {
            name: "Math".into(),
            bases: vec![],
            methods: vec![],
            properties: vec![],
            initializer: None,
        }))?;
        let math_id = self.object_id(&math)?;
        self.set_global("Math", math.clone());
        for (name, op) in [
            ("abs", MathOp::Abs),
            ("acos", MathOp::Acos),
            ("asin", MathOp::Asin),
            ("atan", MathOp::Atan),
            ("atan2", MathOp::Atan2),
            ("ceil", MathOp::Ceil),
            ("cos", MathOp::Cos),
            ("exp", MathOp::Exp),
            ("floor", MathOp::Floor),
            ("log", MathOp::Log),
            ("max", MathOp::Max),
            ("min", MathOp::Min),
            ("pow", MathOp::Pow),
            ("random", MathOp::Random),
            ("round", MathOp::Round),
            ("sin", MathOp::Sin),
            ("sqrt", MathOp::Sqrt),
            ("tan", MathOp::Tan),
        ] {
            self.register_builtin(
                math_id,
                name,
                BuiltinFn::Math(op),
                crate::scripts_ex::STATIC,
                false,
            )?;
        }
        for (name, op) in [
            ("E", MathOp::E),
            ("LOG2E", MathOp::Log2E),
            ("LOG10E", MathOp::Log10E),
            ("LN10", MathOp::Ln10),
            ("LN2", MathOp::Ln2),
            ("PI", MathOp::Pi),
            ("SQRT1_2", MathOp::Sqrt1_2),
            ("SQRT2", MathOp::Sqrt2),
        ] {
            self.register_builtin_property(
                math_id,
                name,
                Some(BuiltinFn::Math(op)),
                None,
                crate::scripts_ex::STATIC,
            )?;
        }
        self.register_random_generator(&math)?;
        Ok(())
    }

    /// Set the session's deterministic Math.random stream. Replay hosts can record
    /// and restore this state separately from script objects.
    pub fn set_random_state(&mut self, state: [u32; 4]) {
        self.random_state = state;
    }
    pub fn random_state(&self) -> [u32; 4] {
        self.random_state
    }

    pub(crate) fn math_call(
        &mut self,
        op: MathOp,
        args: &[Value],
        result_needed: bool,
    ) -> Result<Value> {
        let count = match op {
            MathOp::Atan2 | MathOp::Pow => 2,
            MathOp::Abs
            | MathOp::Acos
            | MathOp::Asin
            | MathOp::Atan
            | MathOp::Ceil
            | MathOp::Cos
            | MathOp::Exp
            | MathOp::Floor
            | MathOp::Log
            | MathOp::Round
            | MathOp::Sin
            | MathOp::Sqrt
            | MathOp::Tan => 1,
            _ => 0,
        };
        ensure!(
            args.len() >= count,
            "Math.{}: not enough arguments",
            op.as_str()
        );
        if !result_needed {
            return Ok(Value::Void);
        }
        let value = match op {
            MathOp::E => consts::E,
            MathOp::Log2E => consts::LOG2_E,
            MathOp::Log10E => consts::LOG10_E,
            MathOp::Ln10 => consts::LN_10,
            MathOp::Ln2 => consts::LN_2,
            MathOp::Pi => consts::PI,
            MathOp::Sqrt1_2 => consts::SQRT_2 / 2.0,
            MathOp::Sqrt2 => consts::SQRT_2,
            MathOp::Random => {
                // tTJSXorshift, used by Kirikiri Z since February 2015.
                let [x, y, z, w] = self.random_state;
                let t = x ^ (x << 11);
                let next = (w ^ (w >> 19)) ^ (t ^ (t >> 8));
                self.random_state = [y, z, w, next];
                next as f64 / 4294967296.0
            }
            MathOp::Max | MathOp::Min => {
                let maximum = op == MathOp::Max;
                let mut result = if maximum {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                };
                for arg in args {
                    let n = arg.real()?;
                    if n.is_nan() {
                        return Ok(Value::Real(f64::NAN));
                    }
                    let preferred_zero = n == 0.0
                        && n.is_sign_negative() != maximum
                        && result.is_sign_negative() == maximum;
                    if preferred_zero || (maximum && n > result) || (!maximum && n < result) {
                        result = n;
                    }
                }
                result
            }
            _ => {
                let n = args[0].real()?;
                match op {
                    MathOp::Abs => n.abs(),
                    MathOp::Acos => n.acos(),
                    MathOp::Asin => n.asin(),
                    MathOp::Atan => n.atan(),
                    MathOp::Atan2 => n.atan2(args[1].real()?),
                    MathOp::Ceil => n.ceil(),
                    MathOp::Cos => n.cos(),
                    MathOp::Exp => n.exp(),
                    MathOp::Floor => n.floor(),
                    MathOp::Log => n.ln(),
                    MathOp::Pow => n.powf(args[1].real()?),
                    MathOp::Round => (n + 0.5).floor(),
                    MathOp::Sin => n.sin(),
                    MathOp::Sqrt => n.sqrt(),
                    MathOp::Tan => n.tan(),
                    _ => unreachable!("registered Math operation"),
                }
            }
        };
        Ok(Value::Real(value))
    }
}
