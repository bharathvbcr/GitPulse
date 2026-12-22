// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! OSC 8 hyperlinks. Cells store an id; this maps it back to the URI.
//!
//! Ids only grow and are never given to another link, so history needs no renumbering. Past
//! the bounds below the oldest links are forgotten: their text stays and no longer opens.

use std::collections::{HashMap, VecDeque};

const MAX_LINKS: usize = 1 << 16;
const MAX_BYTES: usize = 8 << 20;

#[derive(Debug)]
struct Link {
    /// The program's `id=`, by which it says that two links are one.
    name: Option<String>,
    uri: String,
}

impl Link {
    fn bytes(&self) -> usize {
        self.uri.len() + self.name.as_ref().map_or(0, String::len)
    }
}

#[derive(Debug, Default)]
pub(crate) struct Links {
    links: VecDeque<Link>,
    /// Links forgotten; the id of `links[0]` is one more.
    forgotten: u32,
    named: HashMap<(String, String), u32>,
    bytes: usize,
}

impl Links {
    pub(crate) fn uri(&self, id: u32) -> Option<&str> {
        self.get(id).map(|(_, uri)| uri)
    }

    /// The name the program gave the link, and its URI.
    pub(crate) fn get(&self, id: u32) -> Option<(Option<&str>, &str)> {
        let link = self
            .links
            .get(id.checked_sub(self.forgotten + 1)? as usize)?;
        Some((link.name.as_deref(), &link.uri))
    }

    /// The id for a link the program opens. Without a name each one is new.
    pub(crate) fn open(&mut self, name: Option<&str>, uri: &str) -> u32 {
        let key = name.map(|name| (name.to_owned(), uri.to_owned()));
        if let Some(&id) = key.as_ref().and_then(|key| self.named.get(key)) {
            return id;
        }
        let link = Link {
            name: name.map(str::to_owned),
            uri: uri.to_owned(),
        };
        self.bytes += link.bytes();
        self.links.push_back(link);
        let id = self.forgotten + self.links.len() as u32;
        if let Some(key) = key {
            self.named.insert(key, id);
        }
        while self.links.len() > MAX_LINKS || self.bytes > MAX_BYTES {
            let Some(link) = self.links.pop_front() else {
                break;
            };
            self.bytes -= link.bytes();
            self.forgotten += 1;
            if let Some(name) = link.name {
                self.named.remove(&(name, link.uri));
            }
        }
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_join_links_and_the_oldest_are_forgotten() {
        let mut links = Links::default();
        let first = links.open(None, "a");
        assert_ne!(links.open(None, "a"), first);
        let named = links.open(Some("n"), "a");
        assert_eq!(links.open(Some("n"), "a"), named);
        assert_ne!(links.open(Some("n"), "b"), named);
        assert_eq!((links.uri(first), links.uri(0)), (Some("a"), None));
        for i in 0..MAX_LINKS {
            links.open(None, &i.to_string());
        }
        assert_eq!((links.uri(first), links.uri(named)), (None, None));
        assert!(links.named.is_empty());
        let big = "x".repeat(1 << 20);
        for _ in 0..20 {
            let id = links.open(None, &big);
            assert_eq!(links.uri(id).map(str::len), Some(1 << 20));
        }
        assert!(links.bytes <= MAX_BYTES);
    }
}
