//! layerExDraw geometry and registration. API reference: Wamsoft layerExDraw;
//! behavior reference: the installed DLL, exercised with synthetic fixtures.
use crate::{Services, plugins};
use anyhow::{Context, Result, bail, ensure};
use krkrz_tjs::{Value, Vm, unsupported};
use serde::Deserialize;
use std::collections::BTreeMap;
use tiny_skia::Transform;

#[derive(Deserialize)]
struct Exports {
    methods: Vec<String>,
    properties: Vec<String>,
}
#[derive(Deserialize)]
struct Interface {
    constants: BTreeMap<String, i64>,
    classes: BTreeMap<String, Exports>,
    layer: Exports,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum GdiClass {
    PointF,
    RectF,
    Matrix,
}
impl GdiClass {
    fn parse(kind: &str) -> Option<Self> {
        match kind {
            "PointF" => Some(Self::PointF),
            "RectF" => Some(Self::RectF),
            "Matrix" => Some(Self::Matrix),
            _ => None,
        }
    }
}
#[derive(Default)]
pub(crate) struct State {
    pub(crate) link_name: String,
    classes: BTreeMap<String, Value>,
    objects: BTreeMap<(usize, GdiClass), Geometry>,
}
#[derive(Clone)]
enum Geometry {
    Point([f32; 2]),
    Rect([f32; 4]),
    Matrix(Transform, i32),
}
fn real(n: f32) -> Value {
    Value::Real(n as f64)
}
fn number(v: &Value) -> Result<f32> {
    let n = v.real()? as f32;
    ensure!(
        n.is_finite(),
        "GdiPlus geometry requires finite coordinates"
    );
    Ok(n)
}
fn id(v: &Value) -> Result<usize> {
    crate::native_id(v, "GdiPlus")
}
pub(crate) fn register(vm: &mut Vm, link_name: &str) -> Result<State> {
    let exports: Interface = serde_json::from_str(include_str!("../data/layer_draw.json"))?;
    let tag = crate::NativeDomain::GdiPlus.tag();
    let root = {
        let mut binding = vm.register_class("GdiPlus", tag)?;
        binding.methods(&["GdiPlus", "finalize", "addPrivateFont", "getFontList"])?;
        binding.value()
    };
    for (key, value) in exports.constants {
        vm.set_member(&root, &Value::string(&key), Value::Integer(value))?;
    }
    let mut state = State {
        link_name: link_name.into(),
        ..State::default()
    };
    for (name, exports) in exports.classes {
        let class = {
            let mut binding = vm.new_class(
                &name,
                tag,
                &format!("{name}.@initialize"),
                &format!("{name}.@invalidate"),
            )?;
            for method in exports.methods {
                let op = format!("{name}.{method}");
                if name == "RectF" && method == "Union" {
                    binding.static_method(&method, &op)?;
                } else {
                    binding.method(&method, &op)?;
                }
            }
            for property in exports.properties {
                let writable = match name.as_str() {
                    "PointF" => true,
                    "RectF" => matches!(property.as_str(), "x" | "y" | "width" | "height"),
                    "Font" => matches!(
                        property.as_str(),
                        "familyName" | "emSize" | "style" | "forceSelfPathDraw"
                    ),
                    _ => false,
                };
                binding.property(
                    &property,
                    Some(&format!("{name}.get:{property}")),
                    writable
                        .then(|| format!("{name}.set:{property}"))
                        .as_deref(),
                )?;
            }
            binding.value()
        };
        vm.set_member(&root, &Value::string(&name), class.clone())?;
        state.classes.insert(name, class);
    }
    if !vm.has_global("Layer") {
        plugins::declare_class(vm, "Layer", Some(crate::NativeDomain::Layer))?;
    }
    let layer = vm.global("Layer").expect("Layer class is missing");
    let mut layer_binding = vm.bind_native(&layer, crate::NativeDomain::Layer.tag())?;
    for method in exports.layer.methods {
        layer_binding.method(&method, &method)?;
    }
    for property in exports.layer.properties {
        layer_binding.property(
            &property,
            Some(&format!("get:{property}")),
            Some(&format!("set:{property}")),
        )?;
    }
    Ok(state)
}
impl Services {
    fn geometry(&self, id: usize, class: GdiClass) -> Result<&Geometry> {
        self.layer_draw
            .objects
            .get(&(id, class))
            .context("context has no matching GdiPlus native instance")
    }
    fn converted<const N: usize>(
        &mut self,
        vm: &mut Vm,
        v: &Value,
        class: GdiClass,
        fields: [&str; N],
        budget: &mut u64,
    ) -> Result<[f32; N]> {
        if class == GdiClass::Matrix && !matches!(v, Value::Object(r) if r.object().is_some()) {
            bail!("GdiPlus matrix conversion requires a non-null object");
        }
        if matches!(v, Value::Object(r) if r.object().is_none()) {
            bail!("GdiPlus cannot convert a null object to geometry");
        }
        if let Ok(id) = id(v) {
            if let Ok(object) = self.geometry(id, class) {
                let matrix;
                let data: &[f32] = match object {
                    Geometry::Point(p) => p,
                    Geometry::Rect(r) => r,
                    Geometry::Matrix(m, _) => {
                        matrix = elements(*m);
                        &matrix
                    }
                };
                return Ok(data.try_into().expect("matching geometry dimensions"));
            }
            let array = vm.instance_of(v, "Array")?.integer()? != 0;
            let mut result = [0.; N];
            for (i, field) in fields.iter().enumerate().rev() {
                let key = if array {
                    Value::Integer(i as i64)
                } else {
                    Value::string(field)
                };
                // ncbind checks presence through PropGet, then reads the value again.
                vm.get_property(v, &key, true, false, self, budget)?;
                let value = vm.get_property(v, &key, true, false, self, budget)?;
                result[i] = number(&value)?;
            }
            Ok(result)
        } else {
            Ok([0.; N])
        }
    }
    fn new_geometry(
        &mut self,
        vm: &mut Vm,
        kind: &str,
        values: &[f32],
        budget: &mut u64,
    ) -> Result<Value> {
        let class = self.layer_draw.classes[kind].clone();
        vm.construct(
            &class,
            &values.iter().copied().map(real).collect::<Vec<_>>(),
            self,
            budget,
        )
    }
    pub(crate) fn layer_draw_call(
        &mut self,
        vm: &mut Vm,
        operation: &str,
        context: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let Some((kind, op)) = operation.split_once('.') else {
            return Err(unsupported(format!(
                "GdiPlus.{operation} is not implemented"
            )));
        };
        if kind == "RectF" && op == "Union" {
            ensure!(
                args.len() >= 3,
                "GdiPlus.RectF.Union requires three arguments"
            );
            // The native converter passes a temporary RectF for the output:
            // its changed coordinates are not copied back into the TJS object.
            self.converted(
                vm,
                &args[0],
                GdiClass::RectF,
                ["x", "y", "width", "height"],
                budget,
            )?;
            let a = self.converted(
                vm,
                &args[1],
                GdiClass::RectF,
                ["x", "y", "width", "height"],
                budget,
            )?;
            let b = self.converted(
                vm,
                &args[2],
                GdiClass::RectF,
                ["x", "y", "width", "height"],
                budget,
            )?;
            return Ok(Value::Integer(
                ((a[0] + a[2]).max(b[0] + b[2]) > a[0].min(b[0])
                    && (a[1] + a[3]).max(b[1] + b[3]) > a[1].min(b[1]))
                .into(),
            ));
        }
        let id = id(context)?;
        let Some(class) = GdiClass::parse(kind) else {
            if op == "@invalidate" {
                return Ok(Value::Void);
            }
            return Err(unsupported(format!(
                "GdiPlus.{kind} construction is not implemented"
            )));
        };
        if op == "@invalidate" {
            self.layer_draw.objects.remove(&(id, class));
            return Ok(Value::Void);
        }
        if op == "@initialize" {
            let value = match class {
                GdiClass::PointF => Geometry::Point([0.; 2]),
                GdiClass::RectF => Geometry::Rect([0.; 4]),
                GdiClass::Matrix => Geometry::Matrix(Transform::identity(), 0),
            };
            self.layer_draw.objects.insert((id, class), value);
            return Ok(Value::Void);
        }
        let mut object = self.geometry(id, class)?.clone();
        let arg = |i| {
            args.get(i)
                .with_context(|| format!("GdiPlus.{kind}.{op} argument {} is required", i + 1))
        };
        let mut result = Value::Void;
        match &mut object {
            Geometry::Point(p) => match op {
                "PointF" => {
                    *p = [number(arg(0)?)?, number(arg(1)?)?];
                }
                "get:x" => result = real(p[0]),
                "get:y" => result = real(p[1]),
                "set:x" => p[0] = number(arg(0)?)?,
                "set:y" => p[1] = number(arg(0)?)?,
                "Equals" => {
                    let other =
                        self.converted(vm, arg(0)?, GdiClass::PointF, ["x", "y"], budget)?;
                    let Geometry::Point(current) = self.geometry(id, class)? else {
                        unreachable!()
                    };
                    result = Value::Integer((*current == other).into());
                }
                "finalize" => {}
                _ => {
                    return Err(unsupported(format!(
                        "GdiPlus.PointF.{op} is not implemented"
                    )));
                }
            },
            Geometry::Rect(r) => match op {
                "RectF" => {
                    for (i, v) in r.iter_mut().enumerate() {
                        *v = number(arg(i)?)?;
                    }
                }
                "get:x" | "get:left" => result = real(r[0]),
                "get:y" | "get:top" => result = real(r[1]),
                "get:width" => result = real(r[2]),
                "get:height" => result = real(r[3]),
                "get:right" => result = real(r[0] + r[2]),
                "get:bottom" => result = real(r[1] + r[3]),
                "set:x" => r[0] = number(arg(0)?)?,
                "set:y" => r[1] = number(arg(0)?)?,
                "set:width" => r[2] = number(arg(0)?)?,
                "set:height" => r[3] = number(arg(0)?)?,
                "get:bounds" | "Clone" => return self.new_geometry(vm, "RectF", r, budget),
                "get:location" => return self.new_geometry(vm, "PointF", &r[..2], budget),
                "Equals" => {
                    let other = self.converted(
                        vm,
                        arg(0)?,
                        GdiClass::RectF,
                        ["x", "y", "width", "height"],
                        budget,
                    )?;
                    let Geometry::Rect(current) = self.geometry(id, class)? else {
                        unreachable!()
                    };
                    result = Value::Integer((*current == other).into());
                }
                "IsEmptyArea" => result = Value::Integer((r[2] <= 0. || r[3] <= 0.).into()),
                "IntersectsWith" => {
                    let b = self.converted(
                        vm,
                        arg(0)?,
                        GdiClass::RectF,
                        ["x", "y", "width", "height"],
                        budget,
                    )?;
                    let Geometry::Rect(r) = self.geometry(id, class)? else {
                        unreachable!()
                    };
                    result = Value::Integer(
                        (r[0] < b[0] + b[2]
                            && b[0] < r[0] + r[2]
                            && r[1] < b[1] + b[3]
                            && b[1] < r[1] + r[3])
                            .into(),
                    );
                }
                "Offset" => {
                    r[0] += number(arg(0)?)?;
                    r[1] += number(arg(1)?)?;
                }
                "Inflate" | "InflatePoint" => {
                    let p = if op == "Inflate" {
                        [number(arg(0)?)?, number(arg(1)?)?]
                    } else {
                        self.converted(vm, arg(0)?, GdiClass::PointF, ["x", "y"], budget)?
                    };
                    let Geometry::Rect(current) = self.geometry(id, class)? else {
                        unreachable!()
                    };
                    *r = *current;
                    r[0] -= p[0];
                    r[1] -= p[1];
                    r[2] += 2. * p[0];
                    r[3] += 2. * p[1];
                }
                "finalize" => {}
                _ => {
                    return Err(unsupported(format!(
                        "GdiPlus.RectF.{op} is not implemented"
                    )));
                }
            },
            Geometry::Matrix(m, status) => {
                let mut rc = 0;
                match op {
                    "Matrix" => {
                        ensure!(
                            args.is_empty() || args.len() == 6,
                            "GdiPlus.Matrix requires zero or six arguments"
                        );
                        if args.is_empty() {
                            *m = Transform::identity();
                        } else {
                            let mut values = [0.; 6];
                            for (i, v) in values.iter_mut().enumerate() {
                                *v = number(arg(i)?)?;
                            }
                            *m = transform(values);
                        }
                    }
                    "OffsetX" => return Ok(real(m.tx)),
                    "OffsetY" => return Ok(real(m.ty)),
                    "IsIdentity" => return Ok(Value::Integer(m.is_identity().into())),
                    "IsInvertible" => return Ok(Value::Integer((determinant(m) != 0.).into())),
                    "GetLastStatus" => {
                        result = Value::Integer(*status as i64);
                        *status = 0;
                    }
                    "Equals" => {
                        let other = self.converted(
                            vm,
                            arg(0)?,
                            GdiClass::Matrix,
                            ["m11", "m12", "m21", "m22", "dx", "dy"],
                            budget,
                        )?;
                        let Geometry::Matrix(current, _) = self.geometry(id, class)? else {
                            unreachable!()
                        };
                        result = Value::Integer((*current == transform(other)).into());
                    }
                    "Reset" => {
                        *m = Transform::identity();
                        result = Value::Integer(0);
                    }
                    "SetElements" => {
                        let mut values = [0.; 6];
                        for (i, v) in values.iter_mut().enumerate() {
                            *v = number(arg(i)?)?;
                        }
                        *m = transform(values);
                        result = Value::Integer(0);
                    }
                    "Invert" => {
                        // Keep GDI+'s exact-zero test and f32 arithmetic. Skia
                        // rejects some invertible matrices using a tolerance.
                        let det = determinant(m);
                        if det == 0. {
                            rc = 2;
                        } else {
                            let [a, b, c, d, x, y] = elements(*m);
                            *m = transform([
                                d / det,
                                -b / det,
                                -c / det,
                                a / det,
                                (c * y - d * x) / det,
                                (b * x - a * y) / det,
                            ]);
                        }
                        result = Value::Integer(rc);
                    }
                    "Multiply" | "Translate" | "Scale" | "Shear" | "Rotate" | "RotateAt" => {
                        let (n, order) = match op {
                            "Multiply" => (
                                transform(self.converted(
                                    vm,
                                    arg(0)?,
                                    GdiClass::Matrix,
                                    ["m11", "m12", "m21", "m22", "dx", "dy"],
                                    budget,
                                )?),
                                arg(1)?.integer()?,
                            ),
                            "Translate" => (
                                Transform::from_translate(number(arg(0)?)?, number(arg(1)?)?),
                                arg(2)?.integer()?,
                            ),
                            "Scale" => (
                                Transform::from_scale(number(arg(0)?)?, number(arg(1)?)?),
                                arg(2)?.integer()?,
                            ),
                            "Shear" => (
                                Transform::from_skew(number(arg(0)?)?, number(arg(1)?)?),
                                arg(2)?.integer()?,
                            ),
                            _ => {
                                let angle = number(arg(0)?)?;
                                if op == "RotateAt" {
                                    let [x, y] = self.converted(
                                        vm,
                                        arg(1)?,
                                        GdiClass::PointF,
                                        ["x", "y"],
                                        budget,
                                    )?;
                                    (Transform::from_rotate_at(angle, x, y), arg(2)?.integer()?)
                                } else {
                                    (Transform::from_rotate(angle), arg(1)?.integer()?)
                                }
                            }
                        };
                        let Geometry::Matrix(current, current_status) = self.geometry(id, class)?
                        else {
                            unreachable!()
                        };
                        *m = *current;
                        *status = *current_status;
                        if order == 0 {
                            *m = m.pre_concat(n);
                        } else if order == 1 {
                            *m = m.post_concat(n);
                        } else {
                            rc = 2;
                        }
                        result = Value::Integer(rc);
                    }
                    "finalize" => {}
                    _ => {
                        return Err(unsupported(format!(
                            "GdiPlus.Matrix.{op} is not implemented"
                        )));
                    }
                }
                if rc != 0 {
                    *status = rc as i32;
                }
            }
        }
        // A conversion can run script accessors which invalidate the receiver.
        ensure!(
            self.layer_draw.objects.contains_key(&(id, class)),
            "GdiPlus receiver was invalidated during conversion"
        );
        if !matches!(op, "Equals" | "IntersectsWith" | "finalize") {
            self.layer_draw.objects.insert((id, class), object);
        }
        Ok(result)
    }
}
fn transform([a, b, c, d, x, y]: [f32; 6]) -> Transform {
    Transform::from_row(a, b, c, d, x, y)
}
fn elements(m: Transform) -> [f32; 6] {
    [m.sx, m.ky, m.kx, m.sy, m.tx, m.ty]
}
fn determinant(m: &Transform) -> f32 {
    m.sx * m.sy - m.ky * m.kx
}

impl State {
    pub(crate) fn gc_roots(&self, out: &mut Vec<Value>) {
        out.extend(self.classes.values().cloned());
    }
}

#[cfg(test)]
mod tests {
    use crate::Session;
    #[test]
    fn nested_native_classes_release_state_on_invalidation() {
        let project = tempfile::tempdir().unwrap();
        let saves = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join("startup.tjs"),
            r#"
            Plugins.link('layerExDraw.dll');
            class R extends GdiPlus.RectF { function R(){super.RectF(1,2,3,4);} }
            var r=new R(),p=r.location,b=r.bounds;
            invalidate r;invalidate p;invalidate b;
        "#,
        )
        .unwrap();
        let mut session = Session::open(project.path(), Some(saves.path()), None, 10_000).unwrap();
        session.startup().unwrap();
        assert!(session.services.layer_draw.objects.is_empty());
    }
}
