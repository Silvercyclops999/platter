//! Finding other Platters, and Sonos speakers, on the phone. iOS doesn't let
//! an app send raw multicast without a special entitlement, so `mdns-sd`
//! (and the network player search) stay silent there; Apple's own Bonjour
//! (`NSNetService`) is allowed for the types listed in Info.plist
//! (`_platter._tcp`, `_sonos._tcp`). Same [`PeerDirectory`] as
//! [`super::directory`].

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
use parking_lot::Mutex;

use super::directory::{Announce, PeerDirectory, ip_of};
use crate::remote::lan::{FIRST_SCAN, MdnsAnswer};

const TYPE: &str = "_platter._tcp.";
const SONOS_TYPE: &str = "_sonos._tcp.";
const DOMAIN: &str = "local.";

/// Resolved services, by type and instance name ("_platter._tcp.|Desk").
static SEEN: Mutex<Option<HashMap<String, MdnsAnswer>>> = Mutex::new(None);

/// The Bonjour objects, which live on the main thread.
struct Live {
    /// One browser per type, held so the browse keeps running (Bonjour
    /// doesn't keep it).
    browsers: Vec<(&'static str, Retained<AnyObject>)>,
    delegate: Retained<BrowseDelegate>,
    /// Services found and being resolved (Bonjour needs them kept).
    resolving: Vec<Retained<AnyObject>>,
    published: Option<Retained<AnyObject>>,
}

thread_local! {
    static LIVE: std::cell::RefCell<Option<Live>> = const { std::cell::RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PlatterBonjourDelegate"]
    struct BrowseDelegate;

    #[allow(non_snake_case)]
    impl BrowseDelegate {
        #[unsafe(method(netServiceBrowser:didFindService:moreComing:))]
        fn found(&self, _browser: &AnyObject, service: &AnyObject, _more: bool) {
            // SAFETY: Bonjour on the main thread; the service is kept until resolved.
            unsafe {
                let _: () = msg_send![service, setDelegate: self];
                let _: () = msg_send![service, resolveWithTimeout: 5.0f64];
                let kept: Retained<AnyObject> = Retained::retain(service as *const AnyObject as *mut AnyObject).unwrap();
                LIVE.with(|l| {
                    if let Some(live) = l.borrow_mut().as_mut() {
                        live.resolving.push(kept);
                    }
                });
            }
        }

        #[unsafe(method(netServiceBrowser:didRemoveService:moreComing:))]
        fn removed(&self, _browser: &AnyObject, service: &AnyObject, _more: bool) {
            // SAFETY: reading the name and type of a Bonjour service.
            let key = unsafe { format!("{}|{}", service_type(service), service_name(service)) };
            if let Some(seen) = SEEN.lock().as_mut() {
                seen.remove(&key);
            }
            forget(service);
        }

        #[unsafe(method(netServiceDidResolveAddress:))]
        fn resolved(&self, service: &AnyObject) {
            // SAFETY: reading a resolved service's name, port, addresses and TXT.
            let answer = unsafe { answer_of(service) };
            // Addresses can come in over several calls. The service is kept
            // until one on this network shows up, or Bonjour stops.
            let done = answer.as_ref().is_some_and(|(_, a)| a.addrs.iter().any(IpAddr::is_ipv4));
            if let Some((key, a)) = answer {
                SEEN.lock().get_or_insert_with(HashMap::new).insert(key, a);
            }
            if done {
                forget(service);
            }
        }

        #[unsafe(method(netServiceDidStop:))]
        fn stopped(&self, service: &AnyObject) {
            forget(service);
        }

        #[unsafe(method(netService:didNotResolve:))]
        fn not_resolved(&self, service: &AnyObject, _errors: &AnyObject) {
            forget(service);
        }
    }
);

/// Let go of a service once Bonjour is done with it. Later on the main
/// queue, so it isn't released inside its own callback.
fn forget(service: &AnyObject) {
    let ptr = service as *const AnyObject as usize;
    DispatchQueue::main().exec_async(move || {
        LIVE.with(|l| {
            if let Some(live) = l.borrow_mut().as_mut() {
                live.resolving.retain(|r| &**r as *const AnyObject as usize != ptr);
            }
        });
    });
}

unsafe fn service_name(service: &AnyObject) -> String {
    let name: *mut NSString = unsafe { msg_send![service, name] };
    if name.is_null() { String::new() } else { unsafe { (*name).to_string() } }
}

/// The service's type as Bonjour gives it ("_sonos._tcp."). Read by key:
/// the property's name is a Rust keyword.
unsafe fn service_type(service: &AnyObject) -> String {
    let ty: *mut AnyObject = unsafe { msg_send![service, valueForKey: &*NSString::from_str("type")] };
    if ty.is_null() { String::new() } else { unsafe { (*(ty as *mut NSString)).to_string() } }
}

/// A resolved service, and its key in [`SEEN`].
unsafe fn answer_of(service: &AnyObject) -> Option<(String, MdnsAnswer)> {
    unsafe {
        let instance = service_name(service);
        let ty = service_type(service);
        let port: isize = msg_send![service, port];
        let addresses: *mut NSArray<NSData> = msg_send![service, addresses];
        let mut addrs: Vec<IpAddr> = Vec::new();
        if !addresses.is_null() {
            for d in (*addresses).iter() {
                if let Some(ip) = ip_of(&d.to_vec()) {
                    addrs.push(ip);
                }
            }
        }
        addrs.sort_by_key(|a| !a.is_ipv4());
        let mut txt = HashMap::new();
        let record: *mut NSData = msg_send![service, TXTRecordData];
        if !record.is_null() {
            let class = AnyClass::get(c"NSNetService")?;
            let dict: *mut NSDictionary<NSString, NSData> = msg_send![class, dictionaryFromTXTRecordData: record];
            if !dict.is_null() {
                for k in (*dict).allKeys().iter() {
                    if let Some(v) = (*dict).objectForKey(&k) {
                        txt.insert(k.to_string().to_ascii_lowercase(), String::from_utf8_lossy(&v.to_vec()).into_owned());
                    }
                }
            }
        }
        let service = if ty.starts_with(SONOS_TYPE) { crate::remote::dlna::SONOS_SERVICE } else { super::SERVICE };
        (port > 0 && !addrs.is_empty()).then(|| {
            (format!("{ty}|{instance}"), MdnsAnswer { service: service.to_string(), instance, addrs, port: port as u16, txt })
        })
    }
}

/// Start browsing `ty` on the main thread, once (made with the delegate
/// the first time anything is browsed).
fn browse(ty: &'static str) {
    DispatchQueue::main().exec_async(move || {
        // SAFETY: Bonjour objects made and scheduled on the main thread's
        // run loop, kept in LIVE for the app's life.
        unsafe {
            let Some(class) = AnyClass::get(c"NSNetServiceBrowser") else { return };
            LIVE.with(|l| {
                let mut l = l.borrow_mut();
                if l.is_none() {
                    let delegate: Retained<BrowseDelegate> = msg_send![BrowseDelegate::alloc(), init];
                    *l = Some(Live { browsers: Vec::new(), delegate, resolving: Vec::new(), published: None });
                }
                let Some(live) = l.as_mut() else { return };
                if live.browsers.iter().any(|(t, _)| *t == ty) {
                    return;
                }
                let browser: Retained<AnyObject> = msg_send![class, new];
                let _: () = msg_send![&*browser, setDelegate: &*live.delegate];
                let _: () = msg_send![&*browser, searchForServicesOfType: &*NSString::from_str(ty), inDomain: &*NSString::from_str(DOMAIN)];
                live.browsers.push((ty, browser));
            });
        }
    });
}

/// What's been resolved of one kind.
fn seen_of(service: &str) -> Vec<MdnsAnswer> {
    SEEN.lock().as_ref().map(|m| m.values().filter(|a| a.service == service).cloned().collect()).unwrap_or_default()
}

/// Sonos speakers announcing themselves, as hints for the network player
/// search. Browsing starts the first time they're asked for (only while
/// network players are shown), so the Local Network question comes when it
/// means something.
#[derive(Default)]
pub struct BonjourSonos {
    started: Mutex<Option<Instant>>,
}

#[async_trait]
impl crate::remote::dlna::Hints for BonjourSonos {
    async fn hosts(&self) -> Vec<IpAddr> {
        let started = *self.started.lock().get_or_insert_with(|| {
            browse(SONOS_TYPE);
            Instant::now()
        });
        let waited = started.elapsed();
        if waited < FIRST_SCAN {
            tokio::time::sleep(FIRST_SCAN - waited).await;
        }
        seen_of(crate::remote::dlna::SONOS_SERVICE)
            .into_iter()
            .filter_map(|a| a.addrs.iter().find(|ip| crate::remote::dlna::hint_allowed(ip)).copied())
            .collect()
    }
}

/// Bonjour on the phone.
pub struct BonjourPeers {
    started: Instant,
}

impl BonjourPeers {
    pub fn new() -> Arc<Self> {
        browse(TYPE);
        Arc::new(Self { started: Instant::now() })
    }
}

#[async_trait]
impl PeerDirectory for BonjourPeers {
    fn announce(&self, a: &Announce) {
        let (name, port) = (a.id.clone(), a.port);
        let txt: Vec<(String, String)> = a.txt.clone();
        DispatchQueue::main().exec_async(move || {
            // SAFETY: NSNetService made, given its TXT record and published on
            // the main thread; the old one is stopped first.
            unsafe {
                let Some(class) = AnyClass::get(c"NSNetService") else { return };
                LIVE.with(|l| {
                    let mut l = l.borrow_mut();
                    let Some(live) = l.as_mut() else { return };
                    if let Some(old) = live.published.take() {
                        let _: () = msg_send![&*old, stop];
                    }
                    let alloc: *mut AnyObject = msg_send![class, alloc];
                    let raw: *mut AnyObject = msg_send![alloc,
                        initWithDomain: &*NSString::from_str(DOMAIN),
                        type: &*NSString::from_str(TYPE),
                        name: &*NSString::from_str(&name),
                        port: port as i32];
                    // `init…` hands back an owned (+1) object.
                    let Some(svc) = Retained::from_raw(raw) else { return };
                    let keys: Vec<Retained<NSString>> = txt.iter().map(|(k, _)| NSString::from_str(k)).collect();
                    let vals: Vec<Retained<NSData>> = txt.iter().map(|(_, v)| NSData::with_bytes(v.as_bytes())).collect();
                    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
                    let dict = NSDictionary::from_retained_objects(&key_refs, &vals);
                    let record: *mut NSData = msg_send![class, dataFromTXTRecordDictionary: &*dict];
                    if !record.is_null() {
                        let _: bool = msg_send![&*svc, setTXTRecordData: record];
                    }
                    let _: () = msg_send![&*svc, publish];
                    live.published = Some(svc);
                });
            }
        });
    }

    fn withdraw(&self) {
        DispatchQueue::main().exec_async(|| {
            LIVE.with(|l| {
                if let Some(live) = l.borrow_mut().as_mut()
                    && let Some(old) = live.published.take()
                {
                    // SAFETY: stopping our own published service.
                    unsafe {
                        let _: () = msg_send![&*old, stop];
                    }
                }
            });
        });
    }

    async fn scan(&self) -> Vec<MdnsAnswer> {
        let waited = self.started.elapsed();
        if waited < FIRST_SCAN {
            tokio::time::sleep(FIRST_SCAN - waited).await;
        }
        seen_of(super::SERVICE)
    }
}
