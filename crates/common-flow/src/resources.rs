use std::{
    any::{Any, TypeId},
    collections::BTreeMap,
};

/// Every inserted resource must define synchronous abort safety. Called before the
/// value is dropped, on all exits (including stream drop, panic unwinding and removal
/// by replacement). Must not panic or rely on an async runtime. A no-op is appropriate
/// only for stateless resources or resources whose own Drop already provides safety.
pub trait RunResource: Send + 'static {
    fn on_run_drop(&mut self);
}
trait ErasedResource: Send {
    fn as_any_mut(&mut self) -> &mut dyn Any;
}
struct Slot<T: RunResource>(T);
impl<T: RunResource> ErasedResource for Slot<T> {
    fn as_any_mut(&mut self) -> &mut dyn Any {
        &mut self.0
    }
}
impl<T: RunResource> Drop for Slot<T> {
    fn drop(&mut self) {
        self.0.on_run_drop();
    }
}

/// Typed, run-owned resources. Resource cleanup must not depend on destruction order.
/// The kernel never begins transactions; ordinary writes retain domain autocommit
/// semantics. Explicit multi-step transactions opt in by storing a guarded handle.
#[derive(Default)]
pub struct ResourceBag {
    values: BTreeMap<TypeId, Box<dyn ErasedResource>>,
}
impl ResourceBag {
    pub fn insert<T: RunResource>(&mut self, value: T) {
        self.values.insert(TypeId::of::<T>(), Box::new(Slot(value)));
    }
    pub fn get_mut<T: RunResource>(&mut self) -> Option<&mut T> {
        self.values
            .get_mut(&TypeId::of::<T>())?
            .as_any_mut()
            .downcast_mut()
    }
}
/// Consumes an unsafe-to-reuse handle synchronously. Implementations must detach or
/// poison pooled connections before destruction; scheduling rollback alone is not
/// sufficient if the handle can re-enter a pool before that rollback completes.
pub trait Discard: Send + 'static {
    fn discard(self);
}

/// Dirty by default. Drop consumes dirty handles through `Discard`, never normal
/// pooled-handle Drop. Only mark clean after an awaited commit/rollback succeeds.
/// Begin a new transaction through `dirty_mut`, which marks dirty *before* I/O.
pub struct DirtyResource<T: Discard> {
    handle: Option<T>,
    dirty: bool,
}
impl<T: Discard> DirtyResource<T> {
    pub fn new_dirty(handle: T) -> Self {
        Self {
            handle: Some(handle),
            dirty: true,
        }
    }
    pub fn dirty_mut(&mut self) -> &mut T {
        self.dirty = true;
        self.handle.as_mut().expect("live guard")
    }
    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    fn cleanup(&mut self) {
        if self.dirty {
            if let Some(handle) = self.handle.take() {
                handle.discard();
            }
        }
    }
}
impl<T: Discard> RunResource for DirtyResource<T> {
    fn on_run_drop(&mut self) {
        self.cleanup();
    }
}
impl<T: Discard> Drop for DirtyResource<T> {
    fn drop(&mut self) {
        self.cleanup();
    }
}
