//! Small bounded LRU cache for completed suggestions (keyed by provider/model/context
//! and the tail of the prefix + head of the suffix).

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};

pub struct CompletionCache {
    cap: usize,
    entries: HashMap<u64, String>,
    order: VecDeque<u64>,
}

impl CompletionCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn make_key(
        provider: &str,
        base_url: &str,
        model: &str,
        template: &str,
        context_header: &str,
        prefix: &str,
        suffix: &str,
        single_line: bool,
    ) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        provider.hash(&mut hasher);
        base_url.hash(&mut hasher);
        model.hash(&mut hasher);
        template.hash(&mut hasher);
        context_header.hash(&mut hasher);
        tail_chars(prefix, 2048).hash(&mut hasher);
        head_chars(suffix, 512).hash(&mut hasher);
        single_line.hash(&mut hasher);
        hasher.finish()
    }

    pub fn get(&mut self, key: u64) -> Option<String> {
        let value = self.entries.get(&key)?.clone();
        self.order.retain(|k| *k != key);
        self.order.push_back(key);
        Some(value)
    }

    pub fn insert(&mut self, key: u64, value: String) {
        if self.entries.insert(key, value).is_some() {
            self.order.retain(|k| *k != key);
        }
        self.order.push_back(key);
        while self.order.len() > self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

fn tail_chars(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn head_chars(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_and_evicts_lru_entries() {
        let mut cache = CompletionCache::new(2);
        let k1 = CompletionCache::make_key("p", "u", "m", "auto", "", "a", "b", false);
        let k2 = CompletionCache::make_key("p", "u", "m", "auto", "", "c", "d", false);
        let k3 = CompletionCache::make_key("p", "u", "m", "auto", "", "e", "f", false);
        cache.insert(k1, "one".into());
        cache.insert(k2, "two".into());
        assert_eq!(cache.get(k1).as_deref(), Some("one")); // k2 is now oldest
        cache.insert(k3, "three".into());
        assert_eq!(cache.get(k2), None);
        assert_eq!(cache.get(k1).as_deref(), Some("one"));
        assert_eq!(cache.get(k3).as_deref(), Some("three"));
        let other = CompletionCache::make_key("p", "u", "m", "auto", "ctx", "a", "b", false);
        assert_ne!(k1, other);
    }
}
