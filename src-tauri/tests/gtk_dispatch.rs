#![cfg(target_os = "linux")]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// Test the actual adapter linked by the patched TAO runtime, including shutdown
// and main-thread ownership. No second implementation in the test fixture.
// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

// Vendored TAO source, kept byte-for-byte (scripts/vendor-contract.test.ts):
// rustfmt must not rewrite it through this module.
#[rustfmt::skip]
#[path = "../framework/tao/src/platform_impl/linux/main_context_channel.rs"]
mod main_context_channel;

use gtk::glib::{ControlFlow, MainContext};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

fn pump_until(context: &MainContext, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "main-context dispatch timed out");
        context.iteration(false);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn dispatch_preserves_order_thread_affinity_and_closed_channel_errors() {
    let context = MainContext::new();
    let _owner = context.acquire().unwrap();
    let main_thread = std::thread::current().id();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let received = seen.clone();
    let (tx, rx) = async_channel::unbounded();
    let source = main_context_channel::attach(&context, rx, move |value| {
        assert_eq!(std::thread::current().id(), main_thread);
        received.borrow_mut().push(value);
        if value == 127 {
            ControlFlow::Break
        } else {
            ControlFlow::Continue
        }
    });
    let worker = tx.clone();
    std::thread::spawn(move || {
        for value in 0..128 {
            worker.try_send(value).unwrap();
        }
    })
    .join()
    .unwrap();
    pump_until(&context, || seen.borrow().len() == 128);
    assert_eq!(*seen.borrow(), (0..128).collect::<Vec<_>>());
    assert_eq!(tx.try_send(999).unwrap_err().into_inner(), 999);
    drop(source);

    let (tx, rx) = async_channel::unbounded();
    tx.try_send("queued").unwrap();
    let source =
        main_context_channel::attach(&context, rx, |_| panic!("cancelled source dispatched"));
    drop(source);
    assert_eq!(
        tx.try_send("after drop").unwrap_err().into_inner(),
        "after drop"
    );
    context.iteration(false);
}

#[test]
fn continuous_messages_yield_to_other_main_context_sources() {
    let context = MainContext::new();
    let _owner = context.acquire().unwrap();
    let count = Rc::new(Cell::new(0));
    let dispatched = count.clone();
    let (tx, rx) = async_channel::unbounded();
    for value in 0..512 {
        tx.try_send(value).unwrap();
    }
    let source = main_context_channel::attach(&context, rx, move |_| {
        dispatched.set(dispatched.get() + 1);
        ControlFlow::Continue
    });
    let observed = Rc::new(Cell::new(None));
    let observed_by_task = observed.clone();
    let count_at_tick = count.clone();
    let tick = context.spawn_local(async move {
        observed_by_task.set(Some(count_at_tick.get()));
    });
    pump_until(&context, || count.get() == 512 && observed.get().is_some());
    assert!(
        observed.get().unwrap() <= 64,
        "message flood starved other sources"
    );
    drop(tx);
    drop(source);
    tick.abort();
}
