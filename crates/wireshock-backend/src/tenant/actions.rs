//! `POST /api/messages/actions` and `POST /api/messages/actions/batch` —
//! optimistic local apply, then coalesced server execution in the background
//! through the unified [`crate::providers::MailProvider`] framework; on
//! failure the local change is reverted and clients are told to re-pull.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use wireshock_mail::imap::StoreOp;
use wireshock_types::*;

use super::store::{FolderRow, MsgRow};
use super::TenantCtx;
use crate::error::{ApiErr, ApiResult};
use crate::providers::{self, RemoteOp};
use crate::sync::{session, SyncError};
use crate::util::now_ms;

const PENDING_MS: i64 = 120_000;
const MAX_IDS: usize = 1000;
const MAX_BATCH_OPS: usize = 100;
const MAX_BATCH_IDS: usize = 5000;

enum Local {
    Flags { id: i64, flags: Flags },
    Move { id: i64, dest: i64 },
    Delete { id: i64 },
    Category { id: i64, category: Category, remember_sender: Option<String> },
}

pub(crate) struct Plan {
    pub(crate) account: Account,
    /// Pre-batch snapshot of every touched row (first state only, for exact revert).
    snapshots: BTreeMap<i64, MsgRow>,
    local: Vec<Local>,
    remote: Vec<RemoteOp>,
    /// Cumulative (folder_id -> unread delta) applied locally.
    unread: BTreeMap<i64, i64>,
    /// Per-message (folder_id -> unread delta) so partial reverts stay exact.
    msg_unread: BTreeMap<i64, BTreeMap<i64, i64>>,
    /// Message ids whose flags were modified (cleared from pending on remote success).
    flag_ids: BTreeSet<i64>,
    /// Local mutation generation stamped in `apply_local` per message id.
    msg_gens: BTreeMap<i64, u64>,
    /// `(src_folder_id, uid)` removed from source folders by this plan.
    removed_uids: Vec<(i64, u32)>,
}

impl Plan {
    fn new(account: Account) -> Self {
        Self {
            account,
            snapshots: BTreeMap::new(),
            local: Vec::new(),
            remote: Vec::new(),
            unread: BTreeMap::new(),
            msg_unread: BTreeMap::new(),
            flag_ids: BTreeSet::new(),
            msg_gens: BTreeMap::new(),
            removed_uids: Vec::new(),
        }
    }

    fn record_snapshot(&mut self, row: &MsgRow) {
        self.snapshots.entry(row.id).or_insert_with(|| row.clone());
    }

    fn adjust_unread(&mut self, msg_id: i64, folder_id: i64, delta: i64) {
        if delta != 0 {
            *self.unread.entry(folder_id).or_default() += delta;
            *self
                .msg_unread
                .entry(msg_id)
                .or_default()
                .entry(folder_id)
                .or_default() += delta;
        }
    }
}

fn folder_of(
    cache: &mut BTreeMap<i64, Option<FolderRow>>,
    ctx: &TenantCtx,
    id: i64,
) -> ApiResult<Option<FolderRow>> {
    if let Some(f) = cache.get(&id) {
        return Ok(f.clone());
    }
    let f = ctx.store.folder(id)?;
    cache.insert(id, f.clone());
    Ok(f)
}

fn role_folder_of(
    role_cache: &mut HashMap<(String, FolderRole), Option<FolderRow>>,
    folders: &mut BTreeMap<i64, Option<FolderRow>>,
    ctx: &TenantCtx,
    account_id: &str,
    role: FolderRole,
) -> ApiResult<FolderRow> {
    let key = (account_id.to_string(), role);
    let found = if let Some(cached) = role_cache.get(&key) {
        cached.clone()
    } else {
        let f = ctx.store.folder_by_role(account_id, role)?;
        if let Some(ref row) = f {
            folders.insert(row.id, Some(row.clone()));
        }
        role_cache.insert(key, f.clone());
        f
    };
    found.ok_or_else(|| {
        ApiErr::bad_request(format!(
            "No {} folder found on this account",
            super::store::role_str(role)
        ))
    })
}

fn flag_change(action: &MessageAction, f: Flags) -> Option<(Flags, StoreOp, &'static str)> {
    let mut n = f;
    let (op, flag) = match action {
        MessageAction::MarkRead => {
            n.seen = true;
            (StoreOp::Add, "\\Seen")
        }
        MessageAction::MarkUnread => {
            n.seen = false;
            (StoreOp::Remove, "\\Seen")
        }
        MessageAction::Pin => {
            n.flagged = true;
            (StoreOp::Add, "\\Flagged")
        }
        MessageAction::Unpin => {
            n.flagged = false;
            (StoreOp::Remove, "\\Flagged")
        }
        _ => return None,
    };
    (n != f).then_some((n, op, flag))
}

fn op_touches_folder_uids(op: &RemoteOp, folder_id: i64, uids: &HashSet<u32>) -> bool {
    match op {
        RemoteOp::Store { folder, uids: u, .. }
        | RemoteOp::Move { folder, uids: u, .. }
        | RemoteOp::Expunge { folder, uids: u } => {
            folder.id == folder_id && u.iter().any(|x| uids.contains(x))
        }
        RemoteOp::PopDelete { .. } => false,
    }
}

/// Append `new_op` to `ops`, coalescing with an existing compatible operation
/// whenever no intervening operation touches any of the same UIDs in that
/// folder. This preserves strict causal order per message while collapsing
/// bursts like `[MarkRead(1), Archive(1), MarkRead(2), Archive(2), ...]` into
/// `[Store(INBOX, [1, 2, ...], \Seen), Move(INBOX, [1, 2, ...], Archive)]`.
pub(crate) fn push_coalesced_remote(ops: &mut Vec<RemoteOp>, new_op: RemoteOp) {
    match new_op {
        RemoteOp::PopDelete { uidls } => {
            if uidls.is_empty() {
                return;
            }
            if let Some(RemoteOp::PopDelete { uidls: existing }) = ops.iter_mut().find(|o| matches!(o, RemoteOp::PopDelete { .. })) {
                for u in uidls {
                    if !existing.contains(&u) {
                        existing.push(u);
                    }
                }
                return;
            }
            ops.push(RemoteOp::PopDelete { uidls });
        }
        RemoteOp::Store { folder, uids, op, flag } => {
            if uids.is_empty() {
                return;
            }
            let uid_set: HashSet<u32> = uids.iter().copied().collect();
            for i in (0..ops.len()).rev() {
                let matches = matches!(
                    &ops[i],
                    RemoteOp::Store { folder: f, op: o, flag: fl, .. }
                    if f.id == folder.id && *o == op && *fl == flag
                );
                if matches {
                    if let RemoteOp::Store { uids: existing, .. } = &mut ops[i] {
                        for u in uids {
                            if !existing.contains(&u) {
                                existing.push(u);
                            }
                        }
                    }
                    return;
                }
                if op_touches_folder_uids(&ops[i], folder.id, &uid_set) {
                    break;
                }
            }
            ops.push(RemoteOp::Store { folder, uids, op, flag });
        }
        RemoteOp::Move { folder, uids, dest } => {
            if uids.is_empty() {
                return;
            }
            let uid_set: HashSet<u32> = uids.iter().copied().collect();
            for i in (0..ops.len()).rev() {
                let matches = matches!(
                    &ops[i],
                    RemoteOp::Move { folder: f, dest: d, .. }
                    if f.id == folder.id && d.id == dest.id
                );
                if matches {
                    if let RemoteOp::Move { uids: existing, .. } = &mut ops[i] {
                        for u in uids {
                            if !existing.contains(&u) {
                                existing.push(u);
                            }
                        }
                    }
                    return;
                }
                if op_touches_folder_uids(&ops[i], folder.id, &uid_set) {
                    break;
                }
            }
            ops.push(RemoteOp::Move { folder, uids, dest });
        }
        RemoteOp::Expunge { folder, uids } => {
            if uids.is_empty() {
                return;
            }
            let uid_set: HashSet<u32> = uids.iter().copied().collect();
            for i in (0..ops.len()).rev() {
                let matches = matches!(
                    &ops[i],
                    RemoteOp::Expunge { folder: f, .. } if f.id == folder.id
                );
                if matches {
                    if let RemoteOp::Expunge { uids: existing, .. } = &mut ops[i] {
                        for u in uids {
                            if !existing.contains(&u) {
                                existing.push(u);
                            }
                        }
                    }
                    return;
                }
                if op_touches_folder_uids(&ops[i], folder.id, &uid_set) {
                    break;
                }
            }
            ops.push(RemoteOp::Expunge { folder, uids });
        }
    }
}

fn plan_batch(ctx: &TenantCtx, ops: &[ActionOp]) -> ApiResult<Vec<Plan>> {
    // Load all referenced rows once into an in-memory working map so sequential
    // ops in a batch observe earlier mutations cleanly without touching SQLite
    // until the entire batch validates.
    let mut all_ids = Vec::new();
    let mut seen_ids = HashSet::new();
    for op in ops {
        for &id in &op.ids {
            if seen_ids.insert(id) {
                all_ids.push(id);
            }
        }
    }
    let loaded = ctx.store.messages_by_ids(&all_ids)?;
    let mut working: BTreeMap<i64, Option<MsgRow>> =
        loaded.into_iter().map(|r| (r.id, Some(r))).collect();

    let mut accounts: BTreeMap<String, Account> = BTreeMap::new();
    let mut plans: BTreeMap<String, Plan> = BTreeMap::new();
    let mut folders: BTreeMap<i64, Option<FolderRow>> = BTreeMap::new();
    let mut role_folders: HashMap<(String, FolderRole), Option<FolderRow>> = HashMap::new();

    for op in ops {
        // Deduplicate IDs within a single ActionOp while preserving order.
        let mut op_seen = HashSet::new();
        let mut per_account_ids: BTreeMap<String, Vec<i64>> = BTreeMap::new();
        for &id in &op.ids {
            if !op_seen.insert(id) {
                continue;
            }
            if let Some(Some(row)) = working.get(&id) {
                per_account_ids
                    .entry(row.account_id.clone())
                    .or_default()
                    .push(id);
            }
        }

        for (account_id, ids) in per_account_ids {
            if !accounts.contains_key(&account_id) {
                let account = ctx
                    .store
                    .account_row(&account_id)?
                    .and_then(|r| r.account())
                    .ok_or_else(|| ApiErr::not_found("Account"))?;
                accounts.insert(account_id.clone(), account);
            }
            let account = accounts.get(&account_id).unwrap().clone();
            let caps = providers::for_account(&account).capabilities();
            let plan = plans
                .entry(account_id.clone())
                .or_insert_with(|| Plan::new(account.clone()));

            // (src folder id, dest folder id or -1 for expunge) -> uids
            let mut moves: BTreeMap<(i64, i64), Vec<u32>> = BTreeMap::new();
            let mut stores: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
            let mut store_op: Option<(StoreOp, &'static str)> = None;
            let mut pop_deletes: Vec<String> = Vec::new();

            for id in ids {
                let Some(row) = working.get(&id).and_then(|r| r.clone()) else {
                    continue;
                };
                let src = folder_of(&mut folders, ctx, row.folder_id)?
                    .ok_or_else(|| ApiErr::internal("message without folder"))?;
                let src_role = src.role();
                let unseen = row.seen == 0;

                match &op.action {
                    MessageAction::MarkRead
                    | MessageAction::MarkUnread
                    | MessageAction::Pin
                    | MessageAction::Unpin => {
                        let Some((flags, sop, flag)) = flag_change(&op.action, row.flags()) else {
                            continue;
                        };
                        plan.record_snapshot(&row);
                        plan.local.push(Local::Flags { id: row.id, flags });
                        plan.flag_ids.insert(row.id);
                        if flags.seen != row.flags().seen {
                            plan.adjust_unread(row.id, src.id, if flags.seen { -1 } else { 1 });
                        }
                        store_op = Some((sop, flag));
                        if caps.folders && row.uid > 0 {
                            stores.entry(src.id).or_default().push(row.uid as u32);
                        }
                        let mut updated = row;
                        updated.seen = i64::from(flags.seen);
                        updated.flagged = i64::from(flags.flagged);
                        updated.answered = i64::from(flags.answered);
                        updated.draft = i64::from(flags.draft);
                        working.insert(id, Some(updated));
                    }
                    MessageAction::SetCategory {
                        category,
                        remember_sender,
                    } => {
                        let grouping = ctx.store.settings()?.inbox_grouping;
                        if grouping.effective(*category) != *category {
                            return Err(ApiErr::bad_request("This inbox category was deleted"));
                        }
                        plan.record_snapshot(&row);
                        let sender = if *remember_sender {
                            let e = row.from_addr().email.trim().to_ascii_lowercase();
                            (!e.is_empty()).then_some(e)
                        } else {
                            None
                        };
                        plan.local.push(Local::Category {
                            id: row.id,
                            category: *category,
                            remember_sender: sender,
                        });
                    }
                    MessageAction::Delete => {
                        if caps.folders
                            && !matches!(
                                src_role,
                                FolderRole::Trash | FolderRole::Spam | FolderRole::Drafts
                            )
                        {
                            return Err(ApiErr::bad_request(
                                "Permanent delete is only allowed in Trash, Spam or Drafts",
                            ));
                        }
                        plan.record_snapshot(&row);
                        plan.local.push(Local::Delete { id: row.id });
                        plan.flag_ids.remove(&row.id);
                        if unseen {
                            plan.adjust_unread(row.id, src.id, -1);
                        }
                        if !caps.folders {
                            pop_deletes.extend(row.pop_uidl.clone());
                        } else if row.uid > 0 {
                            moves.entry((src.id, -1)).or_default().push(row.uid as u32);
                            plan.removed_uids.push((src.id, row.uid as u32));
                        }
                        working.insert(id, None);
                    }
                    MessageAction::Trash if !caps.folders => {
                        plan.record_snapshot(&row);
                        plan.local.push(Local::Delete { id: row.id });
                        plan.flag_ids.remove(&row.id);
                        if unseen {
                            plan.adjust_unread(row.id, src.id, -1);
                        }
                        pop_deletes.extend(row.pop_uidl.clone());
                        working.insert(id, None);
                    }
                    _ if !caps.folders => {
                        return Err(ApiErr::bad_request("POP3 accounts only have an Inbox"));
                    }
                    MessageAction::Archive if caps.archive_via_all_mail => {
                        if src_role == FolderRole::All {
                            continue;
                        }
                        let all = role_folder_of(
                            &mut role_folders,
                            &mut folders,
                            ctx,
                            &account_id,
                            FolderRole::All,
                        )?;
                        plan.record_snapshot(&row);
                        // The message stays in All Mail (a separate cached row): drop this copy.
                        plan.local.push(Local::Delete { id: row.id });
                        plan.flag_ids.remove(&row.id);
                        if unseen {
                            plan.adjust_unread(row.id, src.id, -1);
                        }
                        if row.uid > 0 {
                            moves.entry((src.id, all.id)).or_default().push(row.uid as u32);
                            plan.removed_uids.push((src.id, row.uid as u32));
                        }
                        working.insert(id, None);
                    }
                    MessageAction::Trash if src_role == FolderRole::Trash => {
                        plan.record_snapshot(&row);
                        plan.local.push(Local::Delete { id: row.id });
                        plan.flag_ids.remove(&row.id);
                        if unseen {
                            plan.adjust_unread(row.id, src.id, -1);
                        }
                        if row.uid > 0 {
                            moves.entry((src.id, -1)).or_default().push(row.uid as u32);
                            plan.removed_uids.push((src.id, row.uid as u32));
                        }
                        working.insert(id, None);
                    }
                    MessageAction::Archive
                    | MessageAction::Trash
                    | MessageAction::Spam
                    | MessageAction::NotSpam
                    | MessageAction::Move { .. } => {
                        let dest = match &op.action {
                            MessageAction::Archive => role_folder_of(
                                &mut role_folders,
                                &mut folders,
                                ctx,
                                &account_id,
                                FolderRole::Archive,
                            )?,
                            MessageAction::Trash => role_folder_of(
                                &mut role_folders,
                                &mut folders,
                                ctx,
                                &account_id,
                                FolderRole::Trash,
                            )?,
                            MessageAction::Spam => role_folder_of(
                                &mut role_folders,
                                &mut folders,
                                ctx,
                                &account_id,
                                FolderRole::Spam,
                            )?,
                            MessageAction::NotSpam => role_folder_of(
                                &mut role_folders,
                                &mut folders,
                                ctx,
                                &account_id,
                                FolderRole::Inbox,
                            )?,
                            MessageAction::Move { folder_id } => {
                                let f = folder_of(&mut folders, ctx, *folder_id)?
                                    .ok_or_else(|| ApiErr::not_found("Folder"))?;
                                if f.account_id != row.account_id || f.selectable == 0 {
                                    return Err(ApiErr::bad_request(
                                        "Cannot move messages to that folder",
                                    ));
                                }
                                f
                            }
                            _ => unreachable!(),
                        };
                        if dest.id == src.id {
                            continue;
                        }
                        plan.record_snapshot(&row);
                        plan.local.push(Local::Move {
                            id: row.id,
                            dest: dest.id,
                        });
                        plan.flag_ids.remove(&row.id);
                        if unseen {
                            plan.adjust_unread(row.id, src.id, -1);
                            plan.adjust_unread(row.id, dest.id, 1);
                        }
                        folders.insert(dest.id, Some(dest.clone()));
                        if row.uid > 0 {
                            moves
                                .entry((src.id, dest.id))
                                .or_default()
                                .push(row.uid as u32);
                            plan.removed_uids.push((src.id, row.uid as u32));
                        }
                        let mut updated = row;
                        updated.folder_id = dest.id;
                        updated.uid = -updated.id;
                        working.insert(id, Some(updated));
                    }
                }
            }

            if let Some((sop, flag)) = store_op {
                for (fid, uids) in stores {
                    if let Some(folder) = folders.get(&fid).cloned().flatten() {
                        push_coalesced_remote(
                            &mut plan.remote,
                            RemoteOp::Store {
                                folder,
                                uids,
                                op: sop,
                                flag,
                            },
                        );
                    }
                }
            }
            for ((src, dest), uids) in moves {
                let Some(folder) = folders.get(&src).cloned().flatten() else {
                    continue;
                };
                if dest < 0 {
                    push_coalesced_remote(&mut plan.remote, RemoteOp::Expunge { folder, uids });
                } else if let Some(dest) = folders
                    .get(&dest)
                    .cloned()
                    .flatten()
                    .or_else(|| ctx.store.folder(dest).ok().flatten())
                {
                    push_coalesced_remote(
                        &mut plan.remote,
                        RemoteOp::Move { folder, uids, dest },
                    );
                }
            }
            if !pop_deletes.is_empty() {
                push_coalesced_remote(
                    &mut plan.remote,
                    RemoteOp::PopDelete { uidls: pop_deletes },
                );
            }
        }
    }

    Ok(plans.into_values().collect())
}

fn apply_local(ctx: &TenantCtx, plan: &mut Plan) -> super::store::SqlResult<()> {
    let pending = now_ms() + PENDING_MS;
    let mut deletes = vec![];
    for l in &plan.local {
        match l {
            Local::Flags { id, flags } => ctx.store.set_flags(*id, *flags, pending)?,
            Local::Move { id, dest } => ctx.store.move_local(*id, *dest, pending)?,
            Local::Delete { id } => deletes.push(*id),
            Local::Category {
                id,
                category,
                remember_sender,
            } => {
                ctx.store.set_category(*id, *category)?;
                if let Some(email) = remember_sender {
                    ctx.store.set_sender_category(email, *category)?;
                    ctx.store.set_sender_messages_category(email, *category)?;
                }
            }
        }
    }
    ctx.store.delete_messages(&deletes)?;
    for (&fid, &delta) in &plan.unread {
        if delta != 0 {
            ctx.store.adjust_folder_unread(fid, delta)?;
        }
    }
    for &id in plan.snapshots.keys() {
        let g = ctx.bump_msg_gen(id);
        plan.msg_gens.insert(id, g);
    }
    for &(fid, uid) in &plan.removed_uids {
        ctx.mark_uid_removed(fid, uid);
    }
    Ok(())
}

/// Revert only the rows in `plan` that have NOT been superseded by a newer
/// local action (so a failed `MarkRead` can never un-archive a message moved
/// or deleted by a subsequent `Archive` batch).
fn revert(ctx: &TenantCtx, plan: &Plan) -> super::store::SqlResult<bool> {
    let mut restored_any = false;
    let mut unread_revert: BTreeMap<i64, i64> = BTreeMap::new();
    for (&id, s) in &plan.snapshots {
        if plan.msg_gens.get(&id).copied() != Some(ctx.current_msg_gen(id)) {
            continue;
        }
        ctx.store.restore_message(s)?;
        restored_any = true;
        if let Some(deltas) = plan.msg_unread.get(&id) {
            for (&fid, &delta) in deltas {
                *unread_revert.entry(fid).or_default() -= delta;
            }
        }
    }
    for (fid, delta) in unread_revert {
        if delta != 0 {
            ctx.store.adjust_folder_unread(fid, delta)?;
        }
    }
    Ok(restored_any)
}

async fn execute(ctx: &TenantCtx, plan: &Plan) -> Result<(), SyncError> {
    if plan.remote.is_empty() {
        return Ok(());
    }
    let row = ctx
        .store
        .account_row(&plan.account.id)?
        .ok_or_else(|| SyncError::Internal("account deleted".into()))?;
    let creds = session::load_creds(ctx, &row)?;
    let provider = providers::for_account(&plan.account);
    provider
        .execute_actions(ctx, &plan.account, &creds, &plan.remote)
        .await
}

/// Execute a single plan with one automatic retry on transient network/IMAP errors.
async fn execute_with_retry(ctx: &TenantCtx, plan: &Plan) -> Result<(), SyncError> {
    let mut attempt = 0u8;
    loop {
        let result = ctx
            .env
            .with_timeout(25_000, execute(ctx, plan))
            .await
            .unwrap_or_else(|| Err(SyncError::Net("Mail server timed out".into())));
        match result {
            Ok(()) => return Ok(()),
            Err(SyncError::Net(ref e)) if attempt == 0 => {
                attempt += 1;
                log::warn!(
                    "action transient error on {} ({e}); retrying once",
                    plan.account.id
                );
                ctx.env.rt.sleep(1_500).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Drain all queued remote action plans for one account strictly sequentially
/// (FIFO) so bursts of `Archive` / `MarkRead` never open competing IMAP
/// sessions or race each other on the same mailbox.
async fn drain_account_actions(ctx: Rc<TenantCtx>, account_id: String) {
    while let Some(plan) = ctx.pop_action_plan(&account_id) {
        let result = execute_with_retry(&ctx, &plan).await;
        for &(fid, uid) in &plan.removed_uids {
            ctx.unmark_uid_removed(fid, uid);
        }
        match result {
            Ok(()) => {
                let flag_ids: Vec<i64> = plan.flag_ids.iter().copied().collect();
                let _ = ctx.store.clear_pending(&flag_ids);
            }
            Err(e) => {
                log::warn!("action failed on {}: {e}; reverting", plan.account.id);
                if matches!(revert(&ctx, &plan), Ok(true)) {
                    ctx.broadcast_changed();
                }
            }
        }
    }
}

pub async fn handle(ctx: &Rc<TenantCtx>, req: ActionRequest) -> ApiResult<OkResponse> {
    if req.ids.len() > MAX_IDS {
        return Err(ApiErr::bad_request(format!(
            "At most {MAX_IDS} messages per action"
        )));
    }
    handle_batch(
        ctx,
        BatchActionRequest {
            client_op_id: req.client_op_id,
            actions: vec![ActionOp {
                ids: req.ids,
                action: req.action,
            }],
        },
    )
    .await
}

pub async fn handle_batch(ctx: &Rc<TenantCtx>, req: BatchActionRequest) -> ApiResult<OkResponse> {
    if req.client_op_id.trim().is_empty() || req.client_op_id.len() > 128 {
        return Err(ApiErr::bad_request("client_op_id is required"));
    }
    if ctx.store.op_result(&req.client_op_id)?.is_some() {
        return Ok(OkResponse { ok: true });
    }
    if req.actions.len() > MAX_BATCH_OPS {
        return Err(ApiErr::bad_request(format!(
            "At most {MAX_BATCH_OPS} operations per batch"
        )));
    }
    let mut total_ids = 0usize;
    for op in &req.actions {
        if op.ids.len() > MAX_IDS {
            return Err(ApiErr::bad_request(format!(
                "At most {MAX_IDS} messages per action"
            )));
        }
        total_ids = total_ids.saturating_add(op.ids.len());
    }
    if total_ids > MAX_BATCH_IDS {
        return Err(ApiErr::bad_request(format!(
            "At most {MAX_BATCH_IDS} total messages per batch"
        )));
    }

    let mut plans = plan_batch(ctx, &req.actions)?;

    // All local effects in one synchronous (atomic) block.
    for plan in &mut plans {
        apply_local(ctx, plan)?;
    }
    ctx.store.put_op(&req.client_op_id, r#"{"ok":true}"#)?;
    ctx.broadcast_changed();

    for plan in plans {
        if plan.remote.is_empty() {
            for &(fid, uid) in &plan.removed_uids {
                ctx.unmark_uid_removed(fid, uid);
            }
            let flag_ids: Vec<i64> = plan.flag_ids.iter().copied().collect();
            let _ = ctx.store.clear_pending(&flag_ids);
            continue;
        }
        let account_id = plan.account.id.clone();
        if ctx.enqueue_action_plan(plan) {
            let c = ctx.clone();
            ctx.spawn(drain_account_actions(c, account_id));
        }
    }
    Ok(OkResponse { ok: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: i64, path: &str, role: &str) -> FolderRow {
        FolderRow {
            id,
            account_id: "acc_1".into(),
            path: path.into(),
            raw_path: path.into(),
            name: path.into(),
            delimiter: Some("/".into()),
            role: role.into(),
            selectable: 1,
            unread: 0,
            total: 0,
            uid_validity: Some(1),
            uid_next: Some(100),
            highest_modseq: None,
            synced_until: None,
            initial_done: 1,
            oldest_reached: 0,
            last_synced_at: 0,
            seq: 1,
        }
    }

    #[test]
    fn coalesces_interleaved_mark_read_and_archive() {
        let inbox = folder(1, "INBOX", "inbox");
        let archive = folder(2, "Archive", "archive");
        let mut ops = Vec::new();
        for uid in [10u32, 11, 12] {
            push_coalesced_remote(
                &mut ops,
                RemoteOp::Store {
                    folder: inbox.clone(),
                    uids: vec![uid],
                    op: StoreOp::Add,
                    flag: "\\Seen",
                },
            );
            push_coalesced_remote(
                &mut ops,
                RemoteOp::Move {
                    folder: inbox.clone(),
                    uids: vec![uid],
                    dest: archive.clone(),
                },
            );
        }
        assert_eq!(ops.len(), 2);
        match &ops[0] {
            RemoteOp::Store { uids, op, flag, .. } => {
                assert_eq!(uids, &[10, 11, 12]);
                assert_eq!(*op, StoreOp::Add);
                assert_eq!(*flag, "\\Seen");
            }
            _ => panic!("expected Store"),
        }
        match &ops[1] {
            RemoteOp::Move { uids, dest, .. } => {
                assert_eq!(uids, &[10, 11, 12]);
                assert_eq!(dest.id, 2);
            }
            _ => panic!("expected Move"),
        }
    }

    #[test]
    fn preserves_causality_for_conflicting_uid_ops() {
        let inbox = folder(1, "INBOX", "inbox");
        let mut ops = Vec::new();
        push_coalesced_remote(
            &mut ops,
            RemoteOp::Store {
                folder: inbox.clone(),
                uids: vec![10],
                op: StoreOp::Add,
                flag: "\\Seen",
            },
        );
        push_coalesced_remote(
            &mut ops,
            RemoteOp::Store {
                folder: inbox.clone(),
                uids: vec![10],
                op: StoreOp::Remove,
                flag: "\\Seen",
            },
        );
        push_coalesced_remote(
            &mut ops,
            RemoteOp::Store {
                folder: inbox.clone(),
                uids: vec![10],
                op: StoreOp::Add,
                flag: "\\Seen",
            },
        );
        // Must NOT collapse the 3rd Store into the 1st because the 2nd Store
        // removes \Seen on UID 10 in between.
        assert_eq!(ops.len(), 3);
    }
}
