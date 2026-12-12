use anyhow::{Result, bail};
use krkrz_tjs::{Host, HostCall, HostTag, Value, Vm, compile};
use std::collections::BTreeMap;

const NATIVE_TAG: HostTag = HostTag(1);

#[derive(Default)]
struct NativeHost {
    instances: BTreeMap<usize, i64>,
}
impl Host for NativeHost {
    fn call(&mut self, _: &mut Vm, call: HostCall<'_>, _: &mut u64) -> Result<Value> {
        assert_eq!(call.tag, NATIVE_TAG);
        let Value::Object(reference) = call.context else {
            bail!("object context required")
        };
        let id = reference.object().unwrap();
        if call.name == "@initialize" {
            self.instances.insert(id, 2);
            return Ok(Value::Void);
        }
        let state = self
            .instances
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("missing instance"))?;
        match call.name {
            "Native" | "setValue" => *state = call.args[0].integer()?,
            "getValue" | "read" => return Ok(Value::Integer(*state)),
            _ => bail!("unexpected native call: {}", call.name),
        }
        Ok(Value::Void)
    }
}

#[test]
fn native_instances_inherit_and_bind_properties_and_methods() {
    let mut vm = Vm::default();
    vm.register_class("Native", NATIVE_TAG)
        .unwrap()
        .methods(&["Native", "read"])
        .unwrap()
        .property("value", Some("getValue"), Some("setValue"))
        .unwrap();
    let source = r#"
        class Derived extends Native {
            var initial=value;
            function Derived(n) { super.Native(n); }
        }
        var a=new Derived(7), b=new Derived(9);
        var f=a.read;
        a.value+=1;
        return a.initial*10000 + f()*1000 + b.value*100 +
               *(&Native.value incontextof a)*10 + (a instanceof 'Native');
    "#;
    let mut host = NativeHost::default();
    let result = vm
        .execute(&compile("native", source).unwrap(), &mut host, &mut 10_000)
        .unwrap();
    assert_eq!(result, Value::Integer(28981));
    assert_eq!(host.instances.len(), 2);
}
