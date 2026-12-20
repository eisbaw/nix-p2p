//! Reduced synchronization models. See ../README.md for the abstraction boundary.
use loom::{
    model::Builder,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{
            AtomicBool, AtomicUsize,
            Ordering::{AcqRel, Acquire, Release},
        },
    },
    thread,
};

fn explore(f: impl Fn() + Send + Sync + 'static) {
    let mut model = Builder::new();
    model.preemption_bound = Some(match std::env::var("MODEL_DEPTH").as_deref() {
        Ok("deep") => 3,
        Ok("mr") | Err(_) => 1,
        _ => panic!("unknown MODEL_DEPTH"),
    });
    model.max_permutations = None;
    model.max_duration = None;
    model.max_branches = 500;
    model.checkpoint_file = None;
    model.check(f);
}

#[derive(Default)]
struct Counts {
    global: AtomicUsize,
    peer: Mutex<usize>,
}

struct Permit {
    counts: Arc<Counts>,
    registered: bool,
    leak: bool,
}

impl Drop for Permit {
    fn drop(&mut self) {
        if self.registered {
            let mut active = self.counts.peer.lock().unwrap();
            assert_eq!(*active, 1);
            *active -= 1;
        }
        if !self.leak {
            assert!(
                self.counts.global.fetch_sub(1, AcqRel) > 0,
                "double release"
            );
        }
    }
}

fn request(counts: Arc<Counts>, leak: bool) {
    let mut held = counts.global.load(Acquire);
    loop {
        if held >= 2 {
            return;
        }
        match counts
            .global
            .compare_exchange_weak(held, held + 1, AcqRel, Acquire)
        {
            Ok(_) => break,
            Err(actual) => held = actual,
        }
    }
    let mut permit = Permit {
        counts: counts.clone(),
        registered: false,
        leak,
    };
    let mut active = counts.peer.lock().unwrap();
    if *active >= 1 {
        return;
    }
    *active += 1;
    permit.registered = true;
    drop(active);
    thread::yield_now(); // cancellation or normal completion both drop the permit
}

fn permits(leak: bool) {
    explore(move || {
        let counts = Arc::new(Counts::default());
        let client = counts.clone();
        let other = thread::spawn(move || request(client, leak));
        request(counts.clone(), false);
        other.join().unwrap();
        assert_eq!(*counts.peer.lock().unwrap(), 0);
        assert_eq!(counts.global.load(Acquire), 0, "lost global reservation");
    });
}

#[test]
#[ignore = "negative control, run first via just security-loom"]
fn planted_leak() {
    permits(true);
}

#[test]
fn release_on_drop_or_refusal() {
    permits(false);
}

#[derive(Default)]
struct Supervisor {
    gate: Mutex<()>,
    closing: AtomicBool,
    commands: Mutex<Vec<&'static str>>,
}

#[test]
fn shutdown_orders_accepted_spawns_before_marker() {
    explore(|| {
        let owner = Arc::new(Supervisor::default());
        let handle = owner.clone();
        let producer = thread::spawn(move || {
            let _gate = handle.gate.lock().unwrap();
            if handle.closing.load(Acquire) {
                return false;
            }
            handle.commands.lock().unwrap().push("spawn");
            true
        });
        {
            let _gate = owner.gate.lock().unwrap();
            owner.closing.store(true, Release);
            owner.commands.lock().unwrap().push("shutdown");
        }
        let accepted = producer.join().unwrap();
        let commands = owner.commands.lock().unwrap();
        assert_eq!(commands.last(), Some(&"shutdown"));
        assert_eq!(commands.len(), 1 + usize::from(accepted));
    });
}

// One key. Closing the watch sender wakes every waiter of this generation.
type Watch = Arc<(Mutex<bool>, Condvar)>;
type Flights = Arc<Mutex<Option<Watch>>>;

struct Owner(Flights, Watch);

impl Drop for Owner {
    fn drop(&mut self) {
        let current = self.0.lock().unwrap().take().unwrap();
        assert!(Arc::ptr_eq(&current, &self.1));
        *self.1.0.lock().unwrap() = true;
        self.1.1.notify_all();
    }
}

fn register(flights: &Flights) -> Result<Owner, Watch> {
    let mut slot = flights.lock().unwrap();
    if let Some(waiter) = &*slot {
        return Err(waiter.clone());
    }
    let sender = Arc::new((Mutex::new(false), Condvar::new()));
    *slot = Some(sender.clone());
    Ok(Owner(flights.clone(), sender))
}

#[test]
fn owner_cancellation_wakes_waiter_or_allows_new_owner() {
    explore(|| {
        let flights = Arc::new(Mutex::new(None));
        let owner = register(&flights).ok().unwrap();
        let concurrent = flights.clone();
        let next = thread::spawn(move || match register(&concurrent) {
            Ok(replacement) => drop(replacement),
            Err(waiter) => {
                let mut closed = waiter.0.lock().unwrap();
                while !*closed {
                    closed = waiter.1.wait(closed).unwrap();
                }
            }
        });
        drop(owner);
        next.join().unwrap();
        assert!(flights.lock().unwrap().is_none());
    });
}
