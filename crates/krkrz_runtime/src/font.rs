//! Script Font state. Rasterization is supplied by the session's FontBook.
use crate::{NativeClass, NativeStore, Services};
use anyhow::{Context, Result};
use krkrz_tjs::{Value, Vm, unsupported};
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Font {
    pub(crate) face: String,
    pub(crate) height: i32,
    pub(crate) angle: i32,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strikeout: bool,
}
impl NativeClass for Font {
    const CLASS: &'static str = "Font";
}
impl Default for Font {
    fn default() -> Self {
        Self {
            face: "ＭＳ ゴシック".into(),
            height: -12,
            angle: 0,
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
        }
    }
}
define_native_props!(font_props for Font {
    fields { face, angle, bold, italic, underline, strikeout }
    custom {
        height: get(f) f.height.to_tjs(), set(f, v) f.height = (v.integer()? as i32).wrapping_abs();
    }
});

pub(crate) fn register(vm: &mut Vm) -> Result<()> {
    let mut binding = vm.register_class("Font", crate::NativeDomain::Font.tag())?;
    binding.methods(&[
        "Font",
        "finalize",
        "getTextWidth",
        "getTextHeight",
        "getEscWidthX",
        "getEscWidthY",
        "getEscHeightX",
        "getEscHeightY",
        "getList",
        "getGlyphDrawRect",
        "mapPrerenderedFont",
        "unmapPrerenderedFont",
    ])?;
    font_props::register(&mut binding)?;
    Ok(())
}
impl Services {
    pub(crate) fn font_call(
        &mut self,
        op_id: u16,
        op: &str,
        context: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let id = NativeStore::<Font>::id(context)?;
        if let Some(value) =
            self.font_objects
                .dispatch_props(id, op_id, args, font_props::dispatch)?
        {
            return Ok(value);
        }
        if let Some(value) = self.font_objects.lifecycle(id, op) {
            return Ok(value);
        }
        if op == "mapPrerenderedFont" {
            let style = self.font_objects.require(id)?.clone();
            let storage = args
                .first()
                .context("Font.mapPrerenderedFont: missing argument 0")?
                .text();
            let data = self.read_storage(&storage)?;
            crate::charge_budget(budget, data.len() as u64, "Font mapping")?;
            self.fonts.map_prerendered(style, data)?;
            return Ok(Value::Void);
        }
        let f = self.font_objects.require_mut(id)?;
        let arg = |i: usize| {
            args.get(i)
                .with_context(|| format!("Font.{op}: missing argument {i}"))
        };
        match op {
            "Font" => {
                if !args.is_empty() {
                    return Err(unsupported(
                        "explicit Font layer constructor is not implemented",
                    ));
                }
            }
            "finalize" => {}
            "unmapPrerenderedFont" => self.fonts.unmap_prerendered(f),
            "getTextWidth" | "getEscWidthX" | "getEscWidthY" | "getEscHeightX"
            | "getEscHeightY" => {
                let Value::String(text) = arg(0)?.unary("string")? else {
                    unreachable!()
                };
                crate::charge_budget(budget, text.len() as u64, "Font measurement")?;
                let angle = f.angle as f64 * (std::f64::consts::PI / 1800.0);
                let extent = if op.starts_with("getEscHeight") {
                    f.height.unsigned_abs() as f64
                } else {
                    self.fonts.measure(f, &text)? as f64
                };
                return Ok(match op {
                    "getTextWidth" => Value::Integer(extent as i64),
                    "getEscWidthX" | "getEscHeightY" => Value::Real(angle.cos() * extent),
                    "getEscWidthY" => Value::Real(angle.sin() * -extent),
                    _ => Value::Real(angle.sin() * extent),
                });
            }
            "getTextHeight" => {
                arg(0)?;
                return Ok(Value::Integer(f.height.wrapping_abs().into()));
            }
            _ => return Err(unsupported(format!("unsupported Font operation: {op}"))),
        }
        Ok(Value::Void)
    }
}
