//! Context belongs to the calling thread and is restored on return or unwind.
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

use serde_json::{Map, Value};

thread_local! {
    static CURRENT: RefCell<Map<String, Value>> = RefCell::new(Map::new());
}

pub struct Guard {
    previous: Map<String, Value>,
    // Dropping on another thread would restore the wrong context.
    _thread: PhantomData<Rc<()>>,
}

pub fn snapshot() -> Map<String, Value> {
    CURRENT.with(|current| current.borrow().clone())
}

pub fn get(name: &str) -> Value {
    CURRENT.with(|current| current.borrow().get(name).cloned().unwrap_or(Value::Null))
}

pub fn enter(fields: Map<String, Value>) -> Guard {
    let previous = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let previous = current.clone();
        current.extend(fields);
        previous
    });
    Guard {
        previous,
        _thread: PhantomData,
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            *current.borrow_mut() = std::mem::take(&mut self.previous);
        });
    }
}
