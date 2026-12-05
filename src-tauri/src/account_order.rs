use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{ErrorKind, Read},
    path::PathBuf,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    account_metadata,
    domain::Service,
    store::{Store, write_atomic},
};

pub(crate) type Positions = BTreeMap<u32, Uuid>;
const PROVIDERS: [Service; 2] = [Service::Codex, Service::Claude];
const MAX_SLOT: u32 = 100_000;
const MAX_STORED_SLOT: u32 = 200_000;
const MAX_BYTES: u64 = 1_048_576;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum OrderIssue {
    Recovered,
    Unavailable,
    InventoryUnavailable,
    NewerSchema,
    Stale,
    Invalid,
    SaveFailed,
    Busy,
    AlreadySaved,
}

impl std::fmt::Display for OrderIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = serde_json::to_value(self).unwrap();
        write!(formatter, "order.{}", code.as_str().unwrap())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OrderView {
    pub revision: u64,
    #[serde(default)]
    pub position_revisions: [u64; 2],
    pub providers: [Service; 2],
    pub codex: Positions,
    pub claude: Positions,
    #[serde(skip_deserializing)]
    pub issue: Option<OrderIssue>,
}

impl Default for OrderView {
    fn default() -> Self {
        Self {
            revision: 0,
            position_revisions: [0; 2],
            providers: PROVIDERS,
            codex: Positions::new(),
            claude: Positions::new(),
            issue: None,
        }
    }
}

impl OrderView {
    pub fn positions(&self, service: Service) -> &Positions {
        match service {
            Service::Codex => &self.codex,
            Service::Claude => &self.claude,
        }
    }

    pub fn positions_revision(&self, service: Service) -> u64 {
        self.position_revisions[usize::from(service == Service::Claude)]
    }

    fn positions_mut(&mut self, service: Service) -> &mut Positions {
        match service {
            Service::Codex => &mut self.codex,
            Service::Claude => &mut self.claude,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Document {
    version: u32,
    order: OrderView,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(crate) enum Edit {
    SwapProviders,
    ResetProviders,
    ResetAccounts {
        service: Service,
    },
    Slot {
        service: Service,
        id: Uuid,
        position: u32,
    },
    Move {
        service: Service,
        id: Uuid,
        anchor: Uuid,
        after: bool,
    },
}

impl Edit {
    pub fn service(self) -> Option<Service> {
        match self {
            Self::SwapProviders | Self::ResetProviders => None,
            Self::ResetAccounts { service }
            | Self::Slot { service, .. }
            | Self::Move { service, .. } => Some(service),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Placement {
    revision: u64,
    position: u32,
}

pub(crate) struct AccountOrder {
    path: PathBuf,
    view: Mutex<OrderView>,
}

fn known(store: &Store, service: Service) -> std::io::Result<Vec<Uuid>> {
    let _lease = store.mutation()?;
    let accounts = if service == Service::Claude {
        store.claude_accounts()?
    } else {
        store.codex_order_inventory()?
    };
    let mut ids = accounts
        .into_iter()
        .map(|a| account_metadata::load(&a.dir).map(|metadata| (a.key, metadata.id)))
        .collect::<std::io::Result<Vec<_>>>()?;
    ids.sort();
    Ok(ids.into_iter().map(|(_, id)| id).collect())
}

fn compact(ids: impl IntoIterator<Item = Uuid>) -> Positions {
    (1..=MAX_STORED_SLOT).zip(ids).collect()
}

fn append(positions: &mut Positions, id: Uuid) -> Result<(), OrderIssue> {
    let at = positions.last_key_value().map_or(1, |(slot, _)| slot + 1);
    if at > MAX_STORED_SLOT {
        return Err(OrderIssue::Invalid);
    }
    positions.insert(at, id);
    Ok(())
}

fn slot(positions: &Positions, id: Uuid) -> Result<u32, OrderIssue> {
    positions
        .iter()
        .find_map(|(key, value)| (*value == id).then_some(*key))
        .ok_or(OrderIssue::Invalid)
}

impl AccountOrder {
    pub fn empty(store: &Store) -> Self {
        Self { path: store.root.with_file_name("account-order.json"), view: Mutex::new(OrderView::default()) }
    }

    pub fn load(store: &Store) -> Self {
        let path = store.root.with_file_name("account-order.json");
        let (mut view, mut persist) = Self::read(&path);
        let mut failed_inventory = false;
        for service in PROVIDERS {
            if let Ok(ids) = known(store, service) {
                let positions = view.positions_mut(service);
                if positions.is_empty() {
                    *positions = compact(ids);
                    persist |= !positions.is_empty();
                    continue;
                }
                let mut seen = HashSet::new();
                let before = positions.len();
                positions.retain(|number, id| {
                    (1..=MAX_STORED_SLOT).contains(number) && ids.contains(id) && seen.insert(*id)
                });
                let recovered = positions.len() != before;
                for id in ids.into_iter().filter(|id| !seen.contains(id)) {
                    if append(positions, id).is_ok() {
                        persist = true;
                    }
                }
                if recovered {
                    if view.issue.is_none() {
                        view.issue = Some(OrderIssue::Recovered);
                    }
                    persist = true;
                }
            } else {
                failed_inventory = true;
            }
        }
        if failed_inventory && view.issue.is_none() {
            view.issue = Some(OrderIssue::InventoryUnavailable);
        }
        let order = Self {
            path,
            view: Mutex::new(view),
        };
        let mut view = order.view.lock().unwrap();
        if persist
            && !matches!(
                view.issue,
                Some(OrderIssue::Unavailable | OrderIssue::NewerSchema)
            )
            && order.persist(&view).is_err()
        {
            view.issue = Some(OrderIssue::SaveFailed);
        }
        drop(view);
        order
    }

    fn read(path: &std::path::Path) -> (OrderView, bool) {
        let failed = |issue| {
            (
                OrderView {
                    issue: Some(issue),
                    ..OrderView::default()
                },
                false,
            )
        };
        if crate::claude::paths::reject_links(path).is_err() {
            return failed(OrderIssue::Unavailable);
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return (OrderView::default(), false);
            }
            Err(_) => return failed(OrderIssue::Unavailable),
        };
        let mut bytes = Vec::new();
        if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > MAX_BYTES
        {
            return failed(OrderIssue::Unavailable);
        }
        let version = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| value["version"].as_u64());
        if version.is_some_and(|version| version > 1) {
            return failed(OrderIssue::NewerSchema);
        }
        let parsed = serde_json::from_slice::<Document>(&bytes);
        match parsed {
            Ok(mut doc) if doc.version == 1 && doc.order.revision < (1 << 53) - 1 => {
                let recovered = doc.order.providers[0] == doc.order.providers[1];
                if recovered {
                    doc.order.providers = PROVIDERS;
                    doc.order.issue = Some(OrderIssue::Recovered);
                }
                (doc.order, recovered)
            }
            _ => failed(OrderIssue::Recovered),
        }
    }

    pub fn view(&self) -> OrderView {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn persist(&self, view: &OrderView) -> Result<(), OrderIssue> {
        let bytes = serde_json::to_vec(&Document {
            version: 1,
            order: view.clone(),
        })
        .map_err(|_| OrderIssue::SaveFailed)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(OrderIssue::SaveFailed);
        }
        write_atomic(&self.path, &bytes).map_err(|_| OrderIssue::SaveFailed)
    }

    fn commit(
        &self,
        current: &mut OrderView,
        mut next: OrderView,
    ) -> Result<OrderView, OrderIssue> {
        if matches!(
            current.issue,
            Some(OrderIssue::NewerSchema | OrderIssue::Unavailable)
        ) {
            return Err(current.issue.unwrap());
        }
        next.issue = None;
        next.revision += 1;
        for service in PROVIDERS {
            if next.positions(service) != current.positions(service) {
                next.position_revisions[usize::from(service == Service::Claude)] = next.revision;
            }
        }
        self.persist(&next)?;
        *current = next.clone();
        Ok(next)
    }

    pub fn edit(&self, store: &Store, revision: u64, edit: Edit) -> Result<OrderView, OrderIssue> {
        let mut current = self.view.lock().unwrap_or_else(|e| e.into_inner());
        if current.revision != revision {
            return Err(OrderIssue::Stale);
        }
        let mut next = current.clone();
        match edit {
            Edit::SwapProviders => next.providers.swap(0, 1),
            Edit::ResetProviders => next.providers = PROVIDERS,
            Edit::ResetAccounts { service } => {
                *next.positions_mut(service) =
                    compact(known(store, service).map_err(|_| OrderIssue::Unavailable)?)
            }
            Edit::Slot {
                service,
                id,
                position,
            } => {
                if !(1..=MAX_SLOT).contains(&position) {
                    return Err(OrderIssue::Invalid);
                }
                let positions = next.positions_mut(service);
                let before = slot(positions, id)?;
                positions.remove(&before);
                if let Some(old) = positions.insert(position, id) {
                    positions.insert(before, old);
                }
            }
            Edit::Move {
                service,
                id,
                anchor,
                after,
            } => {
                if id == anchor {
                    return Err(OrderIssue::Invalid);
                }
                let positions = next.positions_mut(service);
                let keys = positions.keys().copied().collect::<Vec<_>>();
                let mut values = positions.values().copied().collect::<Vec<_>>();
                let before = values
                    .iter()
                    .position(|value| *value == id)
                    .ok_or(OrderIssue::Invalid)?;
                values.remove(before);
                let anchor = values
                    .iter()
                    .position(|value| *value == anchor)
                    .ok_or(OrderIssue::Invalid)?;
                values.insert(anchor + usize::from(after), id);
                *positions = keys.into_iter().zip(values).collect();
            }
        }
        self.commit(&mut current, next)
    }

    pub fn validate_placement(
        &self,
        service: Service,
        request: Placement,
    ) -> Result<(), OrderIssue> {
        let view = self.view.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            view.issue,
            Some(OrderIssue::NewerSchema | OrderIssue::Unavailable)
        ) {
            return Err(view.issue.unwrap());
        }
        if request.revision != view.revision {
            return Err(OrderIssue::Stale);
        }
        if !(1..=MAX_SLOT).contains(&request.position)
            || (request.position..=MAX_STORED_SLOT)
                .all(|position| view.positions(service).contains_key(&position))
        {
            return Err(OrderIssue::Invalid);
        }
        Ok(())
    }

    pub fn enrolled(
        &self,
        store: &Store,
        service: Service,
        placement: Option<(Uuid, Placement)>,
    ) -> Option<OrderView> {
        let ids = match known(store, service) {
            Ok(ids) => ids,
            Err(_) => {
                let mut view = self.view.lock().unwrap_or_else(|e| e.into_inner());
                if view.issue.is_none() {
                    view.issue = Some(OrderIssue::InventoryUnavailable);
                }
                return Some(view.clone());
            }
        };
        let mut current = self.view.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = current.clone();
        let positions = next.positions_mut(service);
        for id in ids {
            if positions.values().any(|stored| *stored == id) {
                continue;
            }
            let position = placement
                .filter(|(chosen, _)| *chosen == id)
                .map(|(_, request)| request.position);
            if let Err(issue) = match position {
                Some(position) => insert(positions, id, position),
                None => append(positions, id),
            } {
                current.issue = Some(issue);
                return Some(current.clone());
            }
        }
        if next == *current {
            return None;
        }
        Some(self.commit(&mut current, next).unwrap_or_else(|issue| {
            current.issue = Some(issue);
            current.clone()
        }))
    }

    pub fn removed(&self, service: Service, id: Uuid) -> Option<OrderView> {
        let mut current = self.view.lock().unwrap_or_else(|e| e.into_inner());
        let at = slot(current.positions(service), id).ok()?;
        let mut next = current.clone();
        next.positions_mut(service).remove(&at);
        Some(self.commit(&mut current, next).unwrap_or_else(|issue| {
            current.issue = Some(issue);
            current.clone()
        }))
    }
}

fn insert(positions: &mut Positions, id: Uuid, requested: u32) -> Result<(), OrderIssue> {
    let free = (requested..=MAX_STORED_SLOT)
        .find(|number| !positions.contains_key(number))
        .ok_or(OrderIssue::Invalid)?;
    for number in (requested..free).rev() {
        let shifted = positions.remove(&number).unwrap();
        positions.insert(number + 1, shifted);
    }
    positions.insert(requested, id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("account_order_tests.rs");
}
