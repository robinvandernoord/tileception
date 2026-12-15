//! Sliding one-hour windows: one per client and one for everybody.

use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    time::{Duration, Instant},
};

pub const WINDOW: Duration = Duration::from_secs(3600);

/// Who a request counts against. An IPv6 client usually holds a whole /64,
/// so its addresses count as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Client(u128);

impl From<IpAddr> for Client {
    fn from(address: IpAddr) -> Self {
        match address.to_canonical() {
            IpAddr::V4(v4) => Self(u128::from(u32::from(v4))),
            IpAddr::V6(v6) => Self(u128::from(v6) >> 64 << 64),
        }
    }
}

/// Why a request has to wait, and for how long.
#[derive(Debug, PartialEq)]
pub enum Limited {
    Client(Duration),
    Everyone(Duration),
}

#[derive(Default)]
pub struct Limiter {
    clients: HashMap<Client, VecDeque<Instant>>,
    filed: VecDeque<Instant>,
}

fn expire(times: &mut VecDeque<Instant>, now: Instant) {
    while times.front().is_some_and(|time| now.duration_since(*time) >= WINDOW) {
        times.pop_front();
    }
}

fn wait(times: &VecDeque<Instant>, now: Instant) -> Duration {
    times.front().map_or(WINDOW, |first| WINDOW.saturating_sub(now.duration_since(*first)))
}

impl Limiter {
    /// Counts an attempt by `client`, whatever becomes of it, so that
    /// rejected spam uses up the sender's hour too.
    pub fn attempt(&mut self, client: Client, per_client: usize, now: Instant) -> Result<(), Limited> {
        self.clients.retain(|_, times| {
            expire(times, now);
            !times.is_empty()
        });
        let times = self.clients.entry(client).or_default();
        if times.len() >= per_client {
            return Err(Limited::Client(wait(times, now)));
        }
        times.push_back(now);
        Ok(())
    }

    /// Whether everybody's hour is used up, without taking a place in it.
    pub fn full(&mut self, global: usize, now: Instant) -> Result<(), Limited> {
        expire(&mut self.filed, now);
        if self.filed.len() >= global {
            return Err(Limited::Everyone(wait(&self.filed, now)));
        }
        Ok(())
    }

    /// Takes a place in everybody's hour for an issue about to be filed.
    /// Checking and taking are one step, so that requests arriving together
    /// cannot share the last place. [`Self::release`] gives it back.
    pub fn reserve(&mut self, global: usize, now: Instant) -> Result<(), Limited> {
        self.full(global, now)?;
        self.filed.push_back(now);
        Ok(())
    }

    /// Gives back the place taken at `now` for an issue that was not filed.
    pub fn release(&mut self, now: Instant) {
        if let Some(index) = self.filed.iter().rposition(|time| *time == now) {
            self.filed.remove(index);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests fail on unexpected values")]
    use super::*;

    fn client(address: &str) -> Client {
        address.parse::<IpAddr>().unwrap().into()
    }

    #[test]
    fn limits_each_client_per_hour() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let (one, other) = (client("192.0.2.1"), client("192.0.2.2"));
        assert_eq!(limiter.attempt(one, 2, start), Ok(()));
        assert_eq!(limiter.attempt(one, 2, start + Duration::from_secs(600)), Ok(()));
        assert_eq!(
            limiter.attempt(one, 2, start + Duration::from_secs(1200)),
            Err(Limited::Client(Duration::from_secs(2400)))
        );
        assert_eq!(limiter.attempt(other, 2, start + Duration::from_secs(1200)), Ok(()));
        // The first attempt has left the window.
        assert_eq!(limiter.attempt(one, 2, start + Duration::from_secs(3600)), Ok(()));
    }

    #[test]
    fn caps_what_everyone_files_per_hour() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        assert_eq!(limiter.reserve(2, start), Ok(()));
        assert_eq!(limiter.reserve(2, later), Ok(()));
        assert_eq!(limiter.full(2, later), Err(Limited::Everyone(Duration::from_secs(3540))));
        assert_eq!(limiter.reserve(2, later), Err(Limited::Everyone(Duration::from_secs(3540))));
        // A place given back is free again, and only that one.
        limiter.release(later);
        assert_eq!(limiter.reserve(2, later), Ok(()));
        assert_eq!(limiter.reserve(2, later), Err(Limited::Everyone(Duration::from_secs(3540))));
        assert_eq!(limiter.reserve(2, start + WINDOW), Ok(()));
    }

    #[test]
    fn an_ipv6_network_is_one_client() {
        assert_eq!(client("2001:db8:1:2::1"), client("2001:db8:1:2:ffff::9"));
        assert_ne!(client("2001:db8:1:2::1"), client("2001:db8:1:3::1"));
        assert_eq!(client("::ffff:192.0.2.1"), client("192.0.2.1"));
    }
}
