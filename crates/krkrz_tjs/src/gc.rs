//! O(1) generational object arena and stop-the-world mark-sweep collection at
//! explicit host safe points. Generational IDs are never reused, so a stale
//! external handle fails validation instead of naming an unrelated object.
use crate::{
    Host, ReadOnlyData, Value, Vm,
    object::{Object, ObjectKind},
};
use anyhow::{Result, ensure};
use std::{
    collections::HashSet,
    ops::{Index, IndexMut},
    sync::Arc,
};

const INDEX_BITS: u32 = 20;
const INDEX_MASK: usize = (1usize << INDEX_BITS) - 1;
const MAX_SLOTS: usize = INDEX_MASK;

struct Slot {
    generation: usize,
    object: Option<Object>,
}

pub(crate) struct ObjectArena {
    slots: Vec<Slot>,
    free: Vec<usize>,
    live: usize,
}

impl ObjectArena {
    pub fn new(global: Object) -> Self {
        Self {
            slots: vec![Slot {
                generation: 0,
                object: Some(global),
            }],
            free: Vec::new(),
            live: 1,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.live
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn decode(id: usize) -> (usize, usize) {
        (id & INDEX_MASK, id >> INDEX_BITS)
    }

    #[inline]
    fn encode(index: usize, generation: usize) -> usize {
        (generation << INDEX_BITS) | index
    }

    pub fn alloc(&mut self, object: Object) -> usize {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index];
            slot.object = Some(object);
            self.live += 1;
            Self::encode(index, slot.generation)
        } else {
            let index = self.slots.len();
            assert!(index <= MAX_SLOTS, "TJS slot space exhausted");
            self.slots.push(Slot {
                generation: 0,
                object: Some(object),
            });
            self.live += 1;
            Self::encode(index, 0)
        }
    }

    #[inline]
    pub fn get(&self, id: usize) -> Option<&Object> {
        let (index, generation) = Self::decode(id);
        let slot = self.slots.get(index)?;
        if slot.generation == generation {
            slot.object.as_ref()
        } else {
            None
        }
    }

    #[inline]
    pub fn get_mut(&mut self, id: usize) -> Option<&mut Object> {
        let (index, generation) = Self::decode(id);
        let slot = self.slots.get_mut(index)?;
        if slot.generation == generation {
            slot.object.as_mut()
        } else {
            None
        }
    }

    pub fn remove(&mut self, id: usize) -> bool {
        let (index, generation) = Self::decode(id);
        if let Some(slot) = self.slots.get_mut(index)
            && slot.generation == generation
            && slot.object.is_some()
        {
            slot.object = None;
            slot.generation = slot
                .generation
                .checked_add(1)
                .expect("TJS handle generation space exhausted");
            self.live -= 1;
            self.free.push(index);
            true
        } else {
            false
        }
    }

    pub fn live_ids(&self) -> Vec<usize> {
        let mut ids = Vec::with_capacity(self.live);
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.object.is_some() {
                ids.push(Self::encode(index, slot.generation));
            }
        }
        ids
    }
}

impl Index<usize> for ObjectArena {
    type Output = Object;
    #[inline]
    fn index(&self, id: usize) -> &Object {
        self.get(id).expect("validated TJS object handle")
    }
}

impl IndexMut<usize> for ObjectArena {
    #[inline]
    fn index_mut(&mut self, id: usize) -> &mut Object {
        self.get_mut(id).expect("validated TJS object handle")
    }
}

#[inline]
fn references(value: &Value, pending: &mut Vec<usize>) {
    if let Value::Object(reference) = value {
        if let Some(id) = reference.object() {
            pending.push(id);
        }
        if let Some(id) = reference.context() {
            pending.push(id);
        }
    }
}

impl Vm {
    pub fn live_objects(&self) -> usize {
        self.objects.len()
    }

    /// Adaptive collection threshold: scales with live heap size to avoid
    /// repeated full-heap scans when many objects are intentionally live.
    pub fn should_collect_garbage(&self) -> bool {
        let threshold = 8192usize.max(self.objects.len() / 2);
        self.allocations_since_gc >= threshold
    }

    fn mark_objects(
        &self,
        host: &impl Host,
        roots: &[Value],
        budget: &mut u64,
    ) -> Result<Vec<bool>> {
        let mut pending = Vec::with_capacity(64);
        pending.push(0);
        pending.push(self.native_array_class);
        for value in self.literal_objects.values().chain(roots) {
            references(value, &mut pending);
        }
        let mut scratch = Vec::new();
        host.gc_roots(&mut scratch);
        for value in scratch.drain(..) {
            references(&value, &mut pending);
        }

        let mut marked = vec![false; self.objects.slot_count()];
        let mut readonly_seen: HashSet<usize> = HashSet::new();
        let mut template_seen: HashSet<usize> = HashSet::new();
        let mut trees = Vec::new();

        while let Some(id) = pending.pop() {
            let (slot_index, _) = ObjectArena::decode(id);
            let object = self
                .objects
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("invalid TJS collection root: {id}"))?;
            if !marked[slot_index] {
                marked[slot_index] = true;
                *budget = budget
                    .checked_sub(1)
                    .ok_or_else(|| crate::unsupported("TJS collection budget exceeded"))?;
                if let Some(owner) = object.owner {
                    pending.push(owner);
                }
                if let Some(table) = object.members_ref() {
                    for value in table.values() {
                        references(value, &mut pending);
                    }
                }
                for template in [&object.template, &object.class_template_cache]
                    .into_iter()
                    .flatten()
                {
                    if template_seen.insert(Arc::as_ptr(template) as usize) {
                        for value in template.values() {
                            references(value, &mut pending);
                        }
                    }
                }
                match &object.kind {
                    ObjectKind::Array(items) => {
                        for value in items {
                            references(value, &mut pending);
                        }
                    }
                    ObjectKind::Property { getter, setter } => {
                        for value in getter.iter().chain(setter) {
                            references(value, &mut pending);
                        }
                    }
                    ObjectKind::VariantProperty(value)
                    | ObjectKind::Method {
                        receiver: value, ..
                    } => references(value, &mut pending),
                    ObjectKind::Super { bases, context } => {
                        pending.extend(bases);
                        pending.push(*context);
                    }
                    ObjectKind::ReadOnly(view) => {
                        trees.push(view.data.clone());
                        while let Some(tree) = trees.pop() {
                            if readonly_seen.insert(Arc::as_ptr(&tree) as usize) {
                                *budget = budget.checked_sub(1).ok_or_else(|| {
                                    crate::unsupported("TJS collection budget exceeded")
                                })?;
                                match tree.as_ref() {
                                    ReadOnlyData::Scalar(value) => references(value, &mut pending),
                                    ReadOnlyData::Array(items) => {
                                        trees.extend(items.iter().cloned())
                                    }
                                    ReadOnlyData::Dictionary(items) => {
                                        trees.extend(items.values().cloned())
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                // Only native instances and namespaces can carry host-owned outgoing edges;
                // each native finalizer carries its HostTag for O(1) targeted tracing.
                if !object.native_finalizers.is_empty() {
                    for finalizer in &object.native_finalizers {
                        host.gc_trace(id, finalizer.tag, &mut scratch);
                    }
                    for value in scratch.drain(..) {
                        references(&value, &mut pending);
                    }
                } else if matches!(object.kind, ObjectKind::Namespace) {
                    host.gc_trace(id, crate::HostTag::NONE, &mut scratch);
                    for value in scratch.drain(..) {
                        references(&value, &mut pending);
                    }
                }
            }
        }
        Ok(marked)
    }

    /// Collect unreachable objects while no script frame is executing.
    ///
    /// The caller must include every externally retained Value in `roots`.
    /// The Host must report its strong roots and native outgoing references.
    /// An omitted handle becomes invalid; IDs are never reused. Script/native
    /// finalizers execute before reclamation and can resurrect invalidated
    /// handles, which remain allocated when reachable after finalization.
    pub fn collect_garbage(
        &mut self,
        host: &mut impl Host,
        roots: &[Value],
        budget: &mut u64,
    ) -> Result<usize> {
        ensure!(
            self.depth == 0 && !self.collecting,
            "TJS collection requires an idle interpreter"
        );
        self.collecting = true;
        let result = self.collect_idle(host, roots, budget);
        self.collecting = false;
        result
    }

    fn collect_idle(
        &mut self,
        host: &mut impl Host,
        roots: &[Value],
        budget: &mut u64,
    ) -> Result<usize> {
        let marked = self.mark_objects(host, roots, budget)?;
        let dead: Vec<usize> = self
            .objects
            .live_ids()
            .into_iter()
            .filter(|&id| {
                let (slot_index, _) = ObjectArena::decode(id);
                !marked.get(slot_index).copied().unwrap_or(false)
            })
            .collect();
        // Keep the whole unreachable graph allocated throughout finalization:
        // a finalizer may call another object which is also unreachable.
        let mut finalized_any = false;
        for &id in &dead {
            let needs_finalize = self.objects.get(id).is_some_and(|object| {
                object.valid
                    && (matches!(object.kind, ObjectKind::Instance)
                        || !object.native_finalizers.is_empty())
            });
            if needs_finalize {
                finalized_any = true;
                self.invalidate(&Value::object(id), host, budget)?;
            }
        }
        // Only re-mark when finalizers actually ran (resurrection check).
        let final_marked = if finalized_any {
            self.mark_objects(host, roots, budget)?
        } else {
            marked
        };
        let mut reclaimed = 0;
        for id in dead {
            let (slot_index, _) = ObjectArena::decode(id);
            if !final_marked.get(slot_index).copied().unwrap_or(false) && self.objects.remove(id) {
                reclaimed += 1;
            }
        }
        self.allocations_since_gc = 0;
        Ok(reclaimed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compile, compile_expression};
    fn eval(vm: &mut Vm, source: &str) -> Value {
        vm.execute(
            &compile_expression("gc", source).unwrap(),
            &mut (),
            &mut 10_000_000,
        )
        .unwrap()
    }
    #[test]
    fn reclaims_cycles_preserves_explicit_roots_and_never_reuses_ids() -> Result<()> {
        let mut vm = Vm::default();
        let baseline = vm.live_objects();
        let retained = eval(&mut vm, "[1,2]");
        let stale = eval(&mut vm, "%[x:1]");
        vm.execute(
            &compile("gc", "for(var i=0;i<2000;i++){var a=[];a.add(a);}")?,
            &mut (),
            &mut 1_000_000,
        )?;
        assert!(
            vm.collect_garbage(&mut (), std::slice::from_ref(&retained), &mut 1_000_000)? >= 2000
        );
        assert_eq!(
            vm.get_member(&retained, &Value::Integer(1), false)?,
            Value::Integer(2)
        );
        assert!(vm.get_member(&stale, &Value::string("x"), false).is_err());
        let fresh = eval(&mut vm, "[]");
        assert_ne!(stale, fresh);
        vm.collect_garbage(&mut (), &[], &mut 1_000_000)?;
        assert_eq!(vm.live_objects(), baseline);
        Ok(())
    }
    #[test]
    fn collection_calls_finalizers_and_traces_native_edges() -> Result<()> {
        struct Native {
            root: Value,
            edge: Value,
        }
        impl Host for Native {
            fn call(&mut self, _: &mut Vm, _: crate::HostCall<'_>, _: &mut u64) -> Result<Value> {
                unreachable!()
            }
            fn gc_roots(&self, out: &mut Vec<Value>) {
                out.push(self.root.clone());
            }
            fn gc_trace(&self, id: usize, _: crate::HostTag, out: &mut Vec<Value>) {
                if self.root == Value::object(id) {
                    out.push(self.edge.clone());
                }
            }
        }
        let mut vm = Vm::default();
        vm.execute(&compile("gc", "var done=0;class C{function finalize(){global.done++;}} function f(){new C();} f();")?, &mut (), &mut 1_000_000)?;
        let mut host = Native {
            root: vm.allocate(ObjectKind::Namespace)?,
            edge: eval(&mut vm, "[123]"),
        };
        vm.collect_garbage(&mut host, &[], &mut 1_000_000)?;
        assert_eq!(vm.global("done"), Some(Value::Integer(1)));
        assert_eq!(
            vm.get_member(&host.edge, &Value::Integer(0), false)?,
            Value::Integer(123)
        );
        vm.collect_garbage(&mut host, &[], &mut 1_000_000)?;
        assert_eq!(vm.global("done"), Some(Value::Integer(1)));
        Ok(())
    }

    #[test]
    fn traces_bound_contexts_and_readonly_scalar_objects() -> Result<()> {
        use std::sync::atomic::AtomicBool;
        let mut vm = Vm::default();
        let bound = eval(
            &mut vm,
            "(function(){return this.answer;}) incontextof %[answer:42]",
        );
        let leaf = eval(&mut vm, "[99]");
        let tree = vm.new_readonly_data(
            Arc::new(ReadOnlyData::Array(vec![Arc::new(ReadOnlyData::Scalar(
                leaf,
            ))])),
            Arc::new(AtomicBool::new(true)),
        )?;
        vm.collect_garbage(&mut (), &[bound.clone(), tree.clone()], &mut 1_000_000)?;
        assert_eq!(
            vm.invoke(&bound, &Value::NULL, &[], &mut (), &mut 1000)?,
            Value::Integer(42)
        );
        let leaf = vm.get_member(&tree, &Value::Integer(0), false)?;
        assert_eq!(
            vm.get_member(&leaf, &Value::Integer(0), false)?,
            Value::Integer(99)
        );
        Ok(())
    }

    #[test]
    fn retained_finalized_handles_survive_and_finalizers_cannot_reenter_collection() -> Result<()> {
        struct Reenter;
        impl Host for Reenter {
            fn call(
                &mut self,
                vm: &mut Vm,
                _: crate::HostCall<'_>,
                budget: &mut u64,
            ) -> Result<Value> {
                assert!(vm.collect_garbage(self, &[], budget).is_err());
                Ok(Value::Void)
            }
        }
        let mut vm = Vm::default();
        vm.bind_global(crate::HostTag::NONE)
            .method("reenter", "reenter")?;
        vm.execute(&compile("gc", "var retained=null;class C{function finalize(){reenter();global.retained=this;}} function f(){new C();}f();")?, &mut Reenter, &mut 1_000_000)?;
        vm.collect_garbage(&mut Reenter, &[], &mut 1_000_000)?;
        let retained = vm.global("retained").unwrap();
        assert_eq!(vm.is_valid(&retained)?, Value::Integer(0));
        vm.collect_garbage(&mut Reenter, &[], &mut 1_000_000)?;
        assert_eq!(vm.is_valid(&retained)?, Value::Integer(0));
        Ok(())
    }
}
