//! Tells people from bots on the forms that email a link: bots type in
//! strangers' addresses, and the emails go out in the site's name.
//!
//! The forms have a field people don't see, which bots fill in
//! ([`TRAP`]), and the time the form was opened, signed so that it can't be
//! made up: a bot that sends the form without opening it has none, and one
//! that does it all at once is too quick.

use hmac::{Hmac, KeyInit, Mac};
use jiff::{SignedDuration, Timestamp};
use maud::{Markup, html};
use sha2::Sha256;
use std::net::IpAddr;

use crate::{Translations, accounts::hex, stripe::decode_hex};

/// The name of the field for bots only: nothing a browser would fill in.
pub const TRAP: &str = "contact_me_by_fax_only";

/// Nobody types an address and presses the button sooner than this.
const QUICKEST: SignedDuration = SignedDuration::from_secs(2);
/// A page can be left open this long before sending its form.
const OPEN_AT_MOST: SignedDuration = SignedDuration::from_hours(24);

/// Signs the times forms are opened, with a key of its own from each start
/// of the site.
pub struct FormGuard {
    key: [u8; 32],
}

impl FormGuard {
    pub fn new() -> Result<Self, String> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|error| format!("no random key: {error}"))?;
        Ok(Self { key })
    }

    fn mac(&self, seconds: i64) -> Option<Hmac<Sha256>> {
        self.mac_of(&seconds.to_string())
    }

    fn mac_of(&self, text: &str) -> Option<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).ok()?;
        mac.update(text.as_bytes());
        Some(mac)
    }

    /// The network of the sender's IP `address`, as a code that tells only
    /// whether two are the same: the key isn't stored, so it can't be turned
    /// back into the address. What one sender easily has many addresses of
    /// is one network: an IPv6 /64, an IPv4 /24.
    pub fn network(&self, address: &str) -> Option<String> {
        let network = match address.trim().parse::<IpAddr>().ok()?.to_canonical() {
            IpAddr::V4(address) => {
                let [a, b, c, _] = address.octets();
                format!("network {a}.{b}.{c}")
            }
            IpAddr::V6(address) => {
                let [a, b, c, d, ..] = address.segments();
                format!("network {a:x}:{b:x}:{c:x}:{d:x}")
            }
        };
        let mac = self.mac_of(&network)?;
        Some(hex(&mac.finalize().into_bytes()))
    }

    /// The time now, signed, to put in a form.
    pub fn stamp(&self, now: Timestamp) -> String {
        let seconds = now.as_second();
        self.mac(seconds).map_or_else(String::new, |mac| {
            format!("{seconds}.{}", hex(&mac.finalize().into_bytes()))
        })
    }

    /// How long ago the form with `stamp` was opened; none if the stamp
    /// isn't the site's or is too old.
    fn age(&self, stamp: &str, now: Timestamp) -> Option<SignedDuration> {
        let (seconds, signature) = stamp.split_once('.')?;
        let seconds = seconds.parse::<i64>().ok()?;
        let signature = decode_hex(signature)?;
        self.mac(seconds)?.verify_slice(&signature).ok()?;
        let age = now.duration_since(Timestamp::from_second(seconds).ok()?);
        (age <= OPEN_AT_MOST).then_some(age)
    }

    /// Whether the form with `stamp` may have been sent by a person.
    pub fn accepts(&self, stamp: &str, now: Timestamp) -> bool {
        self.age(stamp, now).is_some_and(|age| age >= QUICKEST)
    }

    /// The stamp for a form shown again: its own while it's good, so that
    /// someone quick isn't too quick again.
    pub fn renewed(&self, stamp: &str, now: Timestamp) -> String {
        if self.age(stamp, now).is_some() {
            stamp.to_string()
        } else {
            self.stamp(now)
        }
    }
}

/// The fields the guard needs in a form. People don't see the trap or
/// reach it with the keyboard, screen readers skip it, and browsers don't
/// fill it in. It's hidden off the page, not with type="hidden", which bots
/// leave alone.
pub fn fields(t: &Translations, stamp: &str) -> Markup {
    html! {
        input type="hidden" name="opened" value=(stamp);
        div.trap aria-hidden="true" {
            label for=(TRAP) { (t.trap_label) }
            input #(TRAP) type="text" name=(TRAP) tabindex="-1" autocomplete="off";
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_are_one_network() -> Result<(), String> {
        let guard = FormGuard::new()?;
        let one = guard.network("192.0.2.1");
        assert!(one.is_some());
        assert_eq!(one, guard.network("192.0.2.200"));
        assert_eq!(one, guard.network("::ffff:192.0.2.1"));
        assert_ne!(one, guard.network("192.0.3.1"));
        assert_ne!(one, FormGuard::new()?.network("192.0.2.1"), "another key");
        let six = guard.network("2001:db8:1:2::1");
        assert_eq!(six, guard.network("2001:db8:1:2:ffff::9"));
        assert_ne!(six, guard.network("2001:db8:1:3::1"));
        assert_eq!(guard.network(""), None);
        assert_eq!(guard.network("unknown"), None);
        Ok(())
    }

    #[test]
    fn takes_only_its_own_stamps_neither_new_nor_old() -> Result<(), String> {
        let guard = FormGuard::new()?;
        let opened = Timestamp::UNIX_EPOCH + SignedDuration::from_hours(500_000);
        let stamp = guard.stamp(opened);
        let after = |seconds| opened + SignedDuration::from_secs(seconds);

        assert!(!guard.accepts(&stamp, opened), "at once");
        assert!(!guard.accepts(&stamp, after(1)));
        assert!(guard.accepts(&stamp, after(2)));
        assert!(guard.accepts(&stamp, after(24 * 3600)));
        assert!(!guard.accepts(&stamp, after(24 * 3600 + 1)), "too old");
        assert!(!guard.accepts(&stamp, after(-60)), "from the future");

        // Another time with the same signature, another key, no stamp
        let (seconds, signature) = stamp.split_once('.').ok_or("no signature")?;
        let earlier = seconds.parse::<i64>().map_err(|error| error.to_string())? - 60;
        assert!(!guard.accepts(&format!("{earlier}.{signature}"), after(10)));
        assert!(!FormGuard::new()?.accepts(&stamp, after(10)));
        for made_up in ["", ".", "1", "1.", "x.00", "1.zz"] {
            assert!(!guard.accepts(made_up, after(10)), "{made_up}");
        }

        // Shown again, a form keeps its good stamp and gets a new for a bad
        assert_eq!(guard.renewed(&stamp, after(1)), stamp);
        assert_eq!(guard.renewed("", after(1)), guard.stamp(after(1)));
        let next_day = after(24 * 3600 + 1);
        assert_eq!(guard.renewed(&stamp, next_day), guard.stamp(next_day));
        Ok(())
    }
}
