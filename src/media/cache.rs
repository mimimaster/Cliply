use std::collections::HashMap;

use cpui::Bitmap;

use crate::contracts::IMAGE_MEMORY_CACHE_BUDGET_BYTES;

pub type BitmapCacheKey = (i64, u32);

struct CacheEntry {
    last_access: u64,
    bytes: usize,
    bitmap: Bitmap,
}

pub struct BoundedBitmapCache {
    budget_bytes: usize,
    used_bytes: usize,
    generation: u64,
    access_seq: u64,
    decode_count: u64,
    entries: HashMap<BitmapCacheKey, CacheEntry>,
}

impl Default for BoundedBitmapCache {
    fn default() -> Self {
        Self::new(IMAGE_MEMORY_CACHE_BUDGET_BYTES)
    }
}

impl BoundedBitmapCache {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            used_bytes: 0,
            generation: 0,
            access_seq: 0,
            decode_count: 0,
            entries: HashMap::new(),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn decode_count(&self) -> u64 {
        self.decode_count
    }

    pub fn record_decode(&mut self) {
        self.decode_count = self.decode_count.saturating_add(1);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }

    pub fn reset_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.clear();
        self.generation
    }

    pub fn bitmap_bytes(bitmap: &Bitmap) -> usize {
        let (w, h) = bitmap.size();
        (w as usize).saturating_mul(h as usize).saturating_mul(4)
    }

    pub fn get(&mut self, key: BitmapCacheKey) -> Option<Bitmap> {
        let next = self.next_seq();
        let entry = self.entries.get_mut(&key)?;
        entry.last_access = next;
        Some(entry.bitmap.clone())
    }

    pub fn insert_if_current(&mut self, gen: u64, key: BitmapCacheKey, bitmap: Bitmap) -> bool {
        if gen != self.generation {
            return false;
        }
        let entry_bytes = Self::bitmap_bytes(&bitmap);
        if entry_bytes == 0 || entry_bytes > self.budget_bytes {
            return false;
        }

        if let Some(prev) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(prev.bytes);
        }

        while self.used_bytes.saturating_add(entry_bytes) > self.budget_bytes {
            if !self.evict_lru() {
                break;
            }
        }

        if self.used_bytes.saturating_add(entry_bytes) > self.budget_bytes {
            return false;
        }

        let seq = self.next_seq();
        self.used_bytes = self.used_bytes.saturating_add(entry_bytes);
        self.entries.insert(
            key,
            CacheEntry {
                last_access: seq,
                bytes: entry_bytes,
                bitmap,
            },
        );
        true
    }

    pub fn remove_item(&mut self, item_id: i64) {
        let keys: Vec<BitmapCacheKey> = self
            .entries
            .keys()
            .copied()
            .filter(|(id, _)| *id == item_id)
            .collect();
        for key in keys {
            if let Some(prev) = self.entries.remove(&key) {
                self.used_bytes = self.used_bytes.saturating_sub(prev.bytes);
            }
        }
    }

    fn evict_lru(&mut self) -> bool {
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_access)
            .map(|(key, _)| *key);
        let Some(key) = victim else {
            return false;
        };
        if let Some(removed) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(removed.bytes);
            true
        } else {
            false
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.saturating_add(1);
        self.access_seq
    }
}
