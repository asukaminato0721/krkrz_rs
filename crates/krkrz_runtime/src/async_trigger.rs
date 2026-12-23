//! AsyncTrigger and deferred event priority, following Kirikiri EventIntf.cpp.
use crate::{NativeClass, NativeStore, Services, scheduler::EventKind};
use anyhow::{Context, Result, ensure};
use krkrz_tjs::{Value, Vm, unsupported};

struct Trigger {
    constructed: bool,
    owner: Value,
    action: Value,
    cached: bool,
    mode: i32,
}
impl NativeClass for Trigger {
    const CLASS: &'static str = "AsyncTrigger";
    fn constructed(&self) -> bool {
        self.constructed
    }
    fn gc_trace(&self, out: &mut Vec<Value>) {
        out.extend([self.owner.clone(), self.action.clone()]);
    }
}
impl Default for Trigger {
    fn default() -> Self {
        Self {
            constructed: false,
            owner: Value::NULL,
            action: Value::string("action"),
            cached: true,
            mode: 0,
        }
    }
}
#[derive(Default)]
pub(crate) struct State {
    triggers: NativeStore<Trigger>,
}
pub(crate) fn register(vm: &mut Vm) -> Result<()> {
    vm.register_class("AsyncTrigger", crate::NativeDomain::AsyncTrigger.tag())?
        .methods(&["AsyncTrigger", "finalize", "trigger", "cancel", "onFire"])?
        .rw_properties(&["cached", "mode"])?;
    Ok(())
}
impl Services {
    pub(crate) fn async_call(
        &mut self,
        vm: &mut Vm,
        operation: &str,
        context: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let id = NativeStore::<Trigger>::id(context)?;
        let arg = |i: usize| {
            args.get(i)
                .with_context(|| format!("AsyncTrigger.{operation}: missing argument {i}"))
        };
        if operation == "@invalidate" {
            self.events.cancel(id, EventKind::Trigger);
        }
        if let Some(value) = self.async_triggers.triggers.lifecycle(id, operation) {
            return Ok(value);
        }
        let trigger = self.async_triggers.triggers.require_mut(id)?;
        if operation == "AsyncTrigger" {
            if !trigger.constructed {
                let owner = arg(0)?;
                ensure!(
                    matches!(owner, Value::Object(_)),
                    "AsyncTrigger action owner must be an Object"
                );
                trigger.owner = owner.clone();
                if let Some(name) = args.get(1).filter(|v| !matches!(v, Value::Void)) {
                    trigger.action = name.unary("string")?;
                }
                trigger.constructed = true;
            }
            return Ok(Value::Void);
        }
        ensure!(trigger.constructed, "AsyncTrigger constructor has not run");
        match operation {
            "finalize" => {}
            "get:cached" => return Ok(Value::Integer(trigger.cached.into())),
            "get:mode" => return Ok(Value::Integer(trigger.mode.into())),
            "set:cached" => {
                let value = arg(0)?.truth()?;
                if trigger.cached != value {
                    trigger.cached = value;
                    self.events.cancel(id, EventKind::Trigger);
                }
            }
            "set:mode" => {
                let value = arg(0)?.integer()? as i32;
                if trigger.mode != value {
                    trigger.mode = value;
                    self.events.cancel(id, EventKind::Trigger);
                }
            }
            "cancel" => self.events.cancel(id, EventKind::Trigger),
            "trigger" => {
                let cached = trigger.cached;
                let priority = match trigger.mode {
                    1 => 1,
                    2 => 2,
                    _ => 0,
                };
                if cached {
                    self.events.cancel(id, EventKind::Trigger);
                }
                self.events.post(id, EventKind::Trigger, priority)?;
            }
            "onFire" => {
                let owner = trigger.owner.clone();
                let action = trigger.action.clone();
                return self.dispatch_action_event(
                    vm,
                    &owner,
                    Some(&action),
                    "onFire",
                    id,
                    &[],
                    false,
                    budget,
                );
            }
            _ => return Err(unsupported(format!("AsyncTrigger.{operation}"))),
        }
        Ok(Value::Void)
    }
    pub(crate) fn dispatch_async(
        &mut self,
        vm: &mut Vm,
        through: u64,
        priority: i32,
        budget: &mut u64,
    ) -> Result<()> {
        while let Some(event) = self.events.pop(through, priority) {
            let id = event.target;
            crate::charge_budget(budget, 1, "posted event")?;
            let target = Value::object(id);
            match event.kind {
                EventKind::Input(input) => {
                    if self.windows.contains_key(&id) {
                        self.window_posted_input(vm, &target, input, budget)?;
                    }
                }
                kind => {
                    let live = match kind {
                        EventKind::Trigger => self.async_triggers.triggers.contains_key(&id),
                        EventKind::Timer => self.timers.contains_key(&id),
                        EventKind::Input(_) => false,
                    };
                    if live {
                        let callback = vm.get_property(
                            &target,
                            &Value::string(kind.method()),
                            false,
                            false,
                            self,
                            budget,
                        )?;
                        vm.call_function(&callback, &target, &[], self, budget)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl State {
    pub(crate) fn gc_trace(&self, id: usize, out: &mut Vec<Value>) {
        self.triggers.trace(id, out);
    }
}
