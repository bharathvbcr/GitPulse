// Copyright 2019-2024 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

use crate::{Runtime, Webview};

use super::{EmitArgs, Event, EventId, EventTarget};

use std::{
  boxed::Box,
  cell::Cell,
  collections::{HashMap, HashSet, VecDeque},
  sync::{
    Arc, Condvar, Mutex, MutexGuard, TryLockError,
    atomic::{AtomicU32, Ordering},
  },
  thread::ThreadId,
  time::Duration,
};

/// How many actions one emit takes over from others before those on other threads wait
/// for it to end. Without a bound, a thread that emits as fast as the queue empties
/// keeps that emit from ever returning, and the queue grows until memory runs out.
const TAKEN_OVER: usize = 64;

/// How long such an action waits before it is queued all the same. The wait has to end:
/// the handler that is running may itself be waiting for the thread that waits here.
const HAND_OVER_WAIT: Duration = Duration::from_millis(10);

/// What to do with the pending handler when resolving it?
enum Pending {
  Unlisten(EventId),
  Listen {
    id: EventId,
    event: crate::EventName,
    handler: Handler,
  },
  Emit(EmitArgs),
  RemoveForTarget(EventTarget),
}

/// Stored in [`Listeners`] to be called upon, when the event that stored it, is triggered.
struct Handler {
  target: EventTarget,
  callback: Box<dyn Fn(Event) + Send>,
}

impl Handler {
  fn new<F: Fn(Event) + Send + 'static>(target: EventTarget, callback: F) -> Self {
    Self {
      target,
      callback: Box::new(callback),
    }
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct JsHandler {
  target: EventTarget,
  id: EventId,
}

impl JsHandler {
  fn new(target: EventTarget, id: EventId) -> Self {
    Self { target, id }
  }
}

type WebviewLabel = String;

type Handlers = HashMap<crate::EventName, HashMap<EventId, Handler>>;

/// Actions requested while an emit was calling handlers, oldest first.
#[derive(Default)]
struct PendingQueue {
  actions: VecDeque<Pending>,
  /// An emit holds the handlers lock and will run `actions` before releasing it.
  /// Only then may an action be queued: any other holder of the lock is about to
  /// release it without looking here, so an action queued behind it would wait for
  /// an unrelated later event.
  dispatcher: Option<ThreadId>,
  /// Actions queued since that emit began.
  taken_over: usize,
}

/// Holds event handlers and pending event handlers, along with the salts associating them.
struct InnerListeners {
  pending: Mutex<PendingQueue>,
  /// Signalled when an emit has run every queued action and releases the handlers.
  dispatched: Condvar,
  handlers: Mutex<Handlers>,
  js_event_listeners: Mutex<HashMap<WebviewLabel, HashMap<crate::EventName, HashSet<JsHandler>>>>,
  function_name: &'static str,
  listeners_object_name: &'static str,
  next_event_id: Arc<AtomicU32>,
}

/// A self-contained event manager.
#[derive(Clone)]
pub struct Listeners {
  inner: Arc<InnerListeners>,
}

impl Default for Listeners {
  fn default() -> Self {
    Self {
      inner: Arc::new(InnerListeners {
        pending: Mutex::default(),
        dispatched: Condvar::new(),
        handlers: Mutex::default(),
        js_event_listeners: Mutex::default(),
        function_name: "__internal_unstable_listeners_function_id__",
        listeners_object_name: "__internal_unstable_listeners_object_id__",
        next_event_id: Default::default(),
      }),
    }
  }
}

impl Listeners {
  pub(crate) fn next_event_id(&self) -> EventId {
    self.inner.next_event_id.fetch_add(1, Ordering::Relaxed)
  }

  /// Function name to represent the JavaScript event function.
  pub(crate) fn function_name(&self) -> &str {
    self.inner.function_name
  }

  /// Listener object name to represent the JavaScript event listener object.
  pub(crate) fn listeners_object_name(&self) -> &str {
    self.inner.listeners_object_name
  }

  fn pending(&self) -> MutexGuard<'_, PendingQueue> {
    self
      .inner
      .pending
      .lock()
      .expect("poisoned pending event queue")
  }

  /// Locks the handlers to run `action`, or queues it for the emit that is calling
  /// handlers now, which may be on this very thread.
  ///
  /// Every other holder keeps the lock only to edit the map and runs no foreign code
  /// while it does, so it is waited for. So is an emit on another thread that has taken
  /// over enough already, for a moment.
  fn lock_or_queue(&self, action: Pending) -> Option<(MutexGuard<'_, Handlers>, Pending)> {
    let mut waited = false;
    loop {
      match self.inner.handlers.try_lock() {
        Ok(handlers) => return Some((handlers, action)),
        // A handler panicked.
        Err(TryLockError::Poisoned(_)) => {
          self.pending().actions.push_back(action);
          return None;
        }
        Err(TryLockError::WouldBlock) => {
          let mut pending = self.pending();
          if let Some(dispatcher) = pending.dispatcher {
            if !waited
              && pending.taken_over >= TAKEN_OVER
              && dispatcher != std::thread::current().id()
            {
              waited = true;
              drop(
                self
                  .inner
                  .dispatched
                  .wait_timeout(pending, HAND_OVER_WAIT)
                  .expect("poisoned pending event queue"),
              );
              continue;
            }
            pending.taken_over += 1;
            pending.actions.push_back(action);
            return None;
          }
        }
      }
      std::thread::yield_now();
    }
  }

  /// The oldest queued action. With none left, ends the dispatch in the same step, so
  /// nothing can be queued that this emit will not run.
  fn next_pending(&self) -> Option<Pending> {
    let mut pending = self.pending();
    let action = pending.actions.pop_front();
    if action.is_none() {
      pending.dispatcher = None;
      self.inner.dispatched.notify_all();
    }
    action
  }

  /// Runs `action` and returns the handlers it removed. Dropping a handler can run
  /// foreign code, so the caller does that once other threads cannot be waiting for
  /// the lock and this thread may use the listeners again.
  fn apply(handlers: &mut Handlers, action: Pending) -> Vec<Handler> {
    match action {
      Pending::Listen { id, event, handler } => handlers
        .entry(event)
        .or_default()
        .insert(id, handler)
        .into_iter()
        .collect(),
      Pending::Unlisten(id) => handlers
        .values_mut()
        .filter_map(|handlers| handlers.remove(&id))
        .collect(),
      Pending::RemoveForTarget(target) => {
        let removed = handlers
          .values_mut()
          .flat_map(|handlers| handlers.extract_if(|_, handler| handler.target == target))
          .map(|(_, handler)| handler)
          .collect();
        handlers.retain(|_, handlers| !handlers.is_empty());
        removed
      }
      Pending::Emit(args) => {
        Self::call_handlers(handlers, &args, &None::<&dyn Fn(&EventTarget) -> bool>);
        Vec::new()
      }
    }
  }

  /// Runs an action that calls no handler, now or from the emit that is under way.
  fn edit(&self, action: Pending) {
    if let Some((mut handlers, action)) = self.lock_or_queue(action) {
      let removed = Self::apply(&mut handlers, action);
      drop(handlers);
      drop(removed);
    }
  }

  fn call_handlers<F>(handlers: &Handlers, emit_args: &EmitArgs, filter: &Option<F>)
  where
    F: Fn(&EventTarget) -> bool,
  {
    if let Some(handlers) = handlers.get(&emit_args.event) {
      let handlers = handlers.iter();
      let handlers = handlers.filter(|(_, h)| match_any_or_filter(&h.target, filter));
      let mut shared_payload: Option<Arc<str>> = None;
      for (&id, Handler { callback, .. }) in handlers {
        let data = shared_payload
          .get_or_insert_with(|| Arc::from(emit_args.payload.as_str()))
          .clone();
        (callback)(Event::new(id, data))
      }
    }
  }

  /// Adds an event listener.
  pub(crate) fn listen<F: Fn(Event) + Send + 'static>(
    &self,
    event: crate::EventName,
    target: EventTarget,
    handler: F,
  ) -> EventId {
    let id = self.next_event_id();
    let handler = Handler::new(target, handler);
    self.edit(Pending::Listen { id, event, handler });
    id
  }

  /// Listen to an event and immediately unlisten.
  pub(crate) fn once<F: FnOnce(Event) + Send + 'static>(
    &self,
    event: crate::EventName,
    target: EventTarget,
    handler: F,
  ) -> EventId {
    let self_ = self.clone();
    let handler = Cell::new(Some(handler));

    self.listen(event, target, move |event| {
      // This can potentially be called multiple times if the `unlisten` was queued,
      // see https://github.com/tauri-apps/tauri/issues/16214
      if let Some(handler) = handler.take() {
        self_.unlisten(event.id);
        handler(event);
      }
    })
  }

  /// Removes an event listener.
  pub(crate) fn unlisten(&self, id: EventId) {
    self.edit(Pending::Unlisten(id));
  }

  /// Removes every Rust-side event listener registered for the exact given target.
  ///
  /// Called when a window or webview is destroyed so its listeners don't leak.
  /// Global targets such as [`EventTarget::App`], [`EventTarget::Any`] and [`EventTarget::AnyLabel`] are never matched here.
  fn remove_listeners_for_target(&self, target: EventTarget) {
    self.edit(Pending::RemoveForTarget(target));
  }

  /// Emits the given event with its payload based on a filter.
  pub(crate) fn emit_filter<F>(&self, emit_args: EmitArgs, filter: Option<F>) -> crate::Result<()>
  where
    F: Fn(&EventTarget) -> bool,
  {
    let Some((mut handlers, action)) = self.lock_or_queue(Pending::Emit(emit_args)) else {
      return Ok(());
    };
    {
      let mut pending = self.pending();
      pending.dispatcher = Some(std::thread::current().id());
      pending.taken_over = 0;
    }
    if let Pending::Emit(emit_args) = &action {
      Self::call_handlers(&handlers, emit_args, &filter);
    }
    // Whatever asked for the lock meanwhile, on any thread and whether or not this
    // event had a handler: nothing else runs it.
    while let Some(action) = self.next_pending() {
      // Dropped while still dispatching, so what they do on drop is queued.
      drop(Self::apply(&mut handlers, action));
    }

    Ok(())
  }

  /// Emits the given event with its payload.
  pub(crate) fn emit(&self, emit_args: EmitArgs) -> crate::Result<()> {
    self.emit_filter(emit_args, None::<&dyn Fn(&EventTarget) -> bool>)
  }

  pub(crate) fn listen_js(
    &self,
    event: crate::EventName<&str>,
    source_webview_label: &str,
    target: EventTarget,
    id: EventId,
  ) {
    let event = event.into_owned();
    let mut listeners = self.inner.js_event_listeners.lock().unwrap();
    listeners
      .entry(source_webview_label.to_string())
      .or_default()
      .entry(event)
      .or_default()
      .insert(JsHandler::new(target, id));
  }

  pub(crate) fn unlisten_js(&self, event: crate::EventName<&str>, id: EventId) {
    let event = event.into_owned();
    let mut js_listeners = self.inner.js_event_listeners.lock().unwrap();
    let js_listeners = js_listeners.values_mut();
    for js_listeners in js_listeners {
      if let Some(handlers) = js_listeners.get_mut(&event) {
        handlers.retain(|h| h.id != id);

        if handlers.is_empty() {
          js_listeners.remove(&event);
        }
      }
    }
  }

  /// Removes all JS event listeners registered from the given webview.
  fn remove_webview_js_listeners(&self, webview_label: &str) {
    self
      .inner
      .js_event_listeners
      .lock()
      .unwrap()
      .remove(webview_label);
  }

  /// Removes all event listeners associated with a destroyed webview.
  pub(crate) fn remove_webview_listeners(&self, label: &str) {
    self.remove_webview_js_listeners(label);
    self.remove_listeners_for_target(EventTarget::webview(label));
  }

  /// Removes all event listeners associated with a destroyed window.
  pub(crate) fn remove_window_listeners(&self, label: &str) {
    self.remove_listeners_for_target(EventTarget::window(label));
    self.remove_listeners_for_target(EventTarget::webview_window(label));
  }

  pub(crate) fn has_js_listener<F: Fn(&EventTarget) -> bool>(
    &self,
    event: crate::EventName<&str>,
    filter: F,
  ) -> bool {
    let event = event.into_owned();
    let js_listeners = self.inner.js_event_listeners.lock().unwrap();
    js_listeners.values().any(|events| {
      events
        .get(&event)
        .map(|handlers| handlers.iter().any(|handler| filter(&handler.target)))
        .unwrap_or(false)
    })
  }

  pub(crate) fn emit_js_filter<R, F>(
    &self,
    webviews: Vec<Webview<R>>,
    emit_args: &EmitArgs,
    filter: Option<F>,
  ) -> crate::Result<()>
  where
    R: Runtime,
    F: Fn(&EventTarget) -> bool,
  {
    let event = &emit_args.event;
    // `eval` can block until the main thread runs the script, so holding the listeners lock
    // while waiting deadlocks any main thread code that takes it (e.g. `emit`)
    let targets = {
      let js_listeners = self.inner.js_event_listeners.lock().unwrap();
      webviews
        .into_iter()
        .filter_map(|webview| {
          let handlers = js_listeners.get(webview.label())?.get(event)?;
          let ids = handlers
            .iter()
            .filter(|handler| match_any_or_filter(&handler.target, &filter))
            .map(|handler| handler.id)
            .collect::<Vec<_>>();
          Some((webview, ids))
        })
        .collect::<Vec<_>>()
    };

    targets
      .into_iter()
      .try_for_each(|(webview, ids)| webview.emit_js(emit_args, &ids))
  }

  pub(crate) fn emit_js<R>(
    &self,
    webviews: Vec<Webview<R>>,
    emit_args: &EmitArgs,
  ) -> crate::Result<()>
  where
    R: Runtime,
  {
    self.emit_js_filter(webviews, emit_args, None::<&dyn Fn(&EventTarget) -> bool>)
  }
}

#[inline(always)]
fn match_any_or_filter<F: Fn(&EventTarget) -> bool>(
  target: &EventTarget,
  filter: &Option<F>,
) -> bool {
  *target == EventTarget::Any || filter.as_ref().map(|f| f(target)).unwrap_or(true)
}

#[cfg(test)]
mod test {
  use super::*;
  use crate::event::EventTarget;
  use proptest::prelude::*;

  // dummy event handler function
  fn event_fn(s: Event) {
    println!("{s:?}");
  }

  proptest! {
    #![proptest_config(ProptestConfig::with_cases(10000))]

    // check to see if listen() is properly passing keys into the LISTENERS map
    #[test]
    fn listeners_check_key(e in "[a-z]+") {
      let listeners: Listeners = Default::default();
      // clone e as the key
      let key = crate::EventName::new(e).unwrap();
      // pass e and an dummy func into listen
      listeners.listen(key.clone(), EventTarget::Any, event_fn);

      // lock mutex
      let l = listeners.inner.handlers.lock().unwrap();

      // check if the generated key is in the map
      assert!(l.contains_key(&key));
    }

    // check to see if listen inputs a handler function properly into the LISTENERS map.
    #[test]
    fn listeners_check_fn(e in "[a-z]+") {
      let listeners: Listeners = Default::default();
      let key = crate::EventName::new(e).unwrap();
       // pass e and an dummy func into listen
       listeners.listen(key.clone(), EventTarget::Any, event_fn);

       // lock mutex
       let mut l = listeners.inner.handlers.lock().unwrap();

       // check if l contains key
       if l.contains_key(&key) {
        // grab key if it exists
        let handler = l.get_mut(&key);
        // check to see if we get back a handler or not
        match handler {
          // pass on Some(handler)
          Some(_) => {},
          // Fail on None
          None => panic!("handler is None")
        }
      }
    }

    // check to see if on_event properly grabs the stored function from listen.
    #[test]
    fn check_on_event(e in "[a-z]+", d in "[a-z]+") {
      let listeners: Listeners = Default::default();
      let key = crate::EventName::new(e).unwrap();
      // call listen with key and the event_fn dummy func
      listeners.listen(key.clone(), EventTarget::Any, event_fn);
      // call on event with key and d.
      listeners.emit(EmitArgs::new(key.as_str_event(), &d)?)?;

      // lock the mutex
      let l = listeners.inner.handlers.lock().unwrap();

      // assert that the key is contained in the listeners map
      assert!(l.contains_key(&key));
    }
  }

  #[test]
  fn event_no_deadlocks() {
    let listeners = Listeners::default();
    let listeners_clone = listeners.clone();
    let event = crate::EventName::new("test-event".to_owned()).unwrap();
    let event_clone = event.clone();
    listeners.once(event.clone(), EventTarget::Any, move |_event| {
      listeners_clone
        .emit(EmitArgs::new(event_clone.as_str_event(), &()).unwrap())
        .unwrap();
    });
    listeners
      .emit(EmitArgs::new(event.as_str_event(), &()).unwrap())
      .unwrap();
  }

  /// An emit runs what others queue behind it. One that never stops emitting must not
  /// keep it from returning.
  #[test]
  fn an_emit_returns_while_another_thread_never_stops_emitting() {
    use std::sync::atomic::AtomicBool;

    let listeners = Listeners::default();
    let heard = Arc::new(AtomicU32::new(0));
    let count = heard.clone();
    let event = crate::EventName::new("heard".to_owned()).unwrap();
    listeners.listen(event.clone(), EventTarget::Any, move |_| {
      count.fetch_add(1, Ordering::SeqCst);
    });
    let done = Arc::new(AtomicBool::new(false));
    let noisy: Vec<_> = (0..3)
      .map(|_| {
        let (listeners, done) = (listeners.clone(), done.clone());
        std::thread::spawn(move || {
          let event = crate::EventName::new("unheard".to_owned()).unwrap();
          // Bounded, so a failure ends the test instead of filling memory.
          for _ in 0..2_000_000 {
            if done.load(Ordering::SeqCst) {
              return true;
            }
            listeners
              .emit(EmitArgs::new(event.as_str_event(), &()).unwrap())
              .unwrap();
          }
          false
        })
      })
      .collect();
    for _ in 0..200 {
      listeners
        .emit(EmitArgs::new(event.as_str_event(), &()).unwrap())
        .unwrap();
    }
    done.store(true, Ordering::SeqCst);
    for thread in noisy {
      assert!(
        thread.join().unwrap(),
        "an emit was held up until the noise ended"
      );
    }
    assert_eq!(heard.load(Ordering::SeqCst), 200);
  }

  /// A handler may wait for a thread that emits more than one emit takes over.
  #[test]
  fn a_handler_can_wait_for_a_thread_that_emits_a_lot() {
    let listeners = Listeners::default();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let seen = heard.clone();
    let number = crate::EventName::new("number".to_owned()).unwrap();
    listeners.listen(number.clone(), EventTarget::Any, move |event| {
      seen
        .lock()
        .unwrap()
        .push(event.payload().parse::<usize>().unwrap());
    });
    let start = crate::EventName::new("start".to_owned()).unwrap();
    let inner = listeners.clone();
    listeners.listen(start.clone(), EventTarget::Any, move |_| {
      let (inner, number) = (inner.clone(), number.clone());
      std::thread::spawn(move || {
        for n in 0..TAKEN_OVER * 2 {
          inner
            .emit(EmitArgs::new(number.as_str_event(), &n).unwrap())
            .unwrap();
        }
      })
      .join()
      .unwrap();
    });
    listeners
      .emit(EmitArgs::new(start.as_str_event(), &()).unwrap())
      .unwrap();
    assert_eq!(
      *heard.lock().unwrap(),
      (0..TAKEN_OVER * 2).collect::<Vec<_>>()
    );
  }

  #[test]
  fn once_survives_a_replayed_queued_emit() {
    use std::sync::atomic::AtomicBool;

    let listeners = Listeners::default();
    let event = crate::EventName::new("event".to_owned()).unwrap();

    // Since the listeners are stored in a HashMap,
    // use more listens to make it more likely to have one of these to happen before the `once` handler later
    for _ in 0..100 {
      let listeners_clone = listeners.clone();
      let event_clone = event.clone();
      let emitted = AtomicBool::new(false);
      listeners.listen(event.clone(), EventTarget::Any, move |_| {
        // The listener lock is held while handlers run, so this emit is queued.
        if !emitted.swap(true, Ordering::SeqCst) {
          listeners_clone
            .emit(EmitArgs::new(event_clone.as_str_event(), &()).unwrap())
            .unwrap();
        }
      });
    }

    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = calls.clone();

    listeners.once(event.clone(), EventTarget::Any, move |_| {
      calls_clone.fetch_add(1, Ordering::SeqCst);
    });

    listeners
      .emit(EmitArgs::new(event.as_str_event(), &()).unwrap())
      .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn listeners_removed_on_webview_close() {
    let listeners = Listeners::default();
    let event = crate::EventName::new("test-event".to_owned()).unwrap();
    let webview_label = "main";

    let window = listeners.listen(event.clone(), EventTarget::window(webview_label), event_fn);
    // Same label as the window, but a different target kind (multi-webview mode).
    let webview = listeners.listen(event.clone(), EventTarget::webview(webview_label), event_fn);
    let webview_window = listeners.listen(
      event.clone(),
      EventTarget::webview_window(webview_label),
      event_fn,
    );
    let other = listeners.listen(event.clone(), EventTarget::webview("other"), event_fn);
    let app = listeners.listen(event.clone(), EventTarget::App, event_fn);
    let any = listeners.listen(event.clone(), EventTarget::Any, event_fn);
    let labeled = listeners.listen(event.clone(), EventTarget::labeled(webview_label), event_fn);

    let id = listeners.next_event_id();
    listeners.listen_js(
      event.as_str_event(),
      webview_label,
      EventTarget::webview(webview_label),
      id,
    );
    assert!(listeners.has_js_listener(event.as_str_event(), |_| true));

    listeners.remove_webview_listeners(webview_label);

    assert!(!listeners.has_js_listener(event.as_str_event(), |_| true));

    let lock = listeners.inner.handlers.lock().unwrap();
    let remaining: HashSet<EventId> = lock.get(&event).unwrap().keys().copied().collect();

    // only the exact `Webview { label: "main" }` listener is gone
    assert!(!remaining.contains(&webview));
    // same label but different kind is kept
    assert!(remaining.contains(&window));
    assert!(remaining.contains(&webview_window));
    // unrelated and global listeners are kept
    assert!(remaining.contains(&other));
    assert!(remaining.contains(&app));
    assert!(remaining.contains(&any));
    assert!(remaining.contains(&labeled));
  }
}
