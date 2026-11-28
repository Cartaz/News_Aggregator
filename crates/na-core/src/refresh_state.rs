//! Authoritative operational state for feed refresh operations.

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RefreshScope {
    #[default]
    Idle,
    All,
    Feed,
}

impl RefreshScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::All => "all",
            Self::Feed => "feed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshStateSnapshot {
    pub active: bool,
    pub scope: RefreshScope,
    pub source_id: String,
    pub current: usize,
    pub total: usize,
    pub feeds: Vec<String>,
    pub operation_id: u64,
}

#[derive(Debug, Clone, Default)]
pub struct RefreshState {
    pub active: bool,
    pub scope: RefreshScope,
    pub source_id: String,
    pub current: usize,
    pub total: usize,
    pub active_feed_ids: BTreeSet<String>,
    pub operation_id: u64,
}

impl RefreshState {
    pub fn begin(&mut self, scope: RefreshScope, total: usize, source_id: impl Into<String>) {
        let source_id = source_id.into();
        self.operation_id += 1;
        self.active = true;
        self.scope = scope;
        self.current = 0;
        self.total = total;
        self.active_feed_ids.clear();
        if scope == RefreshScope::Feed && !source_id.is_empty() {
            self.active_feed_ids.insert(source_id.clone());
        }
        self.source_id = source_id;
    }

    pub fn progress(&mut self, current: usize, total: Option<usize>) {
        if let Some(t) = total {
            self.total = self.total.max(t);
        }
        self.current = self.current.max(current);
        if self.total > 0 {
            self.current = self.current.min(self.total);
        }
    }

    pub fn feed_started(&mut self, source_id: &str) {
        if self.active && !source_id.is_empty() {
            self.active_feed_ids.insert(source_id.to_string());
        }
    }

    pub fn feed_finished(&mut self, source_id: &str) {
        self.active_feed_ids.remove(source_id);
    }

    pub fn finish(&mut self) {
        if self.total > 0 {
            self.current = self.total;
        }
        self.active = false;
        self.scope = RefreshScope::Idle;
        self.source_id.clear();
        self.active_feed_ids.clear();
    }

    pub fn snapshot(&self) -> RefreshStateSnapshot {
        RefreshStateSnapshot {
            active: self.active,
            scope: self.scope,
            source_id: self.source_id.clone(),
            current: self.current,
            total: self.total,
            feeds: self.active_feed_ids.iter().cloned().collect(),
            operation_id: self.operation_id,
        }
    }
}
