use fragile::Fragile;
use gtk::gio::Icon;
use once_cell::sync::Lazy;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};

const ICON_CACHE_CAPACITY: usize = 128;

pub struct IconLruCache {
    capacity: usize,
    map: HashMap<String, Icon>,
    order: VecDeque<String>,
}

impl IconLruCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            map: HashMap::with_capacity(capacity),
            order: VecDeque::with_capacity(capacity),
        }
    }

    pub fn get(&mut self, key: &str) -> Option<Icon> {
        if let Some(icon) = self.map.get(key).cloned() {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.to_string());
            Some(icon)
        } else {
            None
        }
    }

    pub fn insert(&mut self, key: String, icon: Icon) {
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        } else if self.map.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, icon);
    }
}

pub static ICON_MAP: Lazy<Arc<Fragile<RwLock<IconLruCache>>>> =
    Lazy::new(|| Arc::new(Fragile::new(RwLock::new(IconLruCache::new(ICON_CACHE_CAPACITY)))));
