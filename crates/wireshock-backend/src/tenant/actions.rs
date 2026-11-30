//! `POST /api/messages/actions` — optimistic local apply, then server
//! execution in the background; on failure the local change is reverted and
//! clients are told to re-pull (`ServerEvent::Changed`).

use std::collections::BTreeMap;
use std::rc::Rc;

use wireshock_mail::imap::{StoreOp, UidSet};
use wireshock_types::*;

use super::store::{FolderRow, MsgRow};
use super::TenantCtx;
use crate::error::{ApiErr, ApiResult};
use crate::sync::{self, session, SyncError};
use crate::util::now_ms;

const PENDING_MS: i64 = 120_000;
const MAX_IDS: usize = 1000;

enum Local {
    Flags { id: i64, flags: Flags },
    Move { id: i64, dest: i64 },
    Delete { id: i64 },
    Category { id: i64, category: Category, remember_sender: Option<String> },
}

// Built once per action and consumed immediately; boxing buys nothing here.
#[allow(clippy::large_enum_variant)]
enum Remote {
    Store { folder: FolderRow, uids: Vec<u32>, op: StoreOp, flag: &'static str },
    Move { folder: FolderRow, uids: Vec<u32>, dest: FolderRow },
    Expunge { folder: FolderRow, uids: Vec<u32> },
    PopDelete { uidls: Vec<String> },
}

struct Plan {
    account: Account,
    snapshots: Vec<MsgRow>,
    local: Vec<Local>,
    remote: Vec<Remote>,
    /// (folder id, unread delta) applied locally, reversed on revert.
    unread: Vec<(i64, i64)>,
}

fn folder_of(cache: &mut BTreeMap<i64, Option<FolderRow>>, ctx: &TenantCtx, id: i64) -> ApiResult<Option<FolderRow>> {
    if let Some(f) = cache.get(&id) {
        return Ok(f.clone());
    }
    let f = ctx.store.folder(id)?;
    cache.insert(id, f.clone());
    Ok(f)
}

fn plan_account(ctx: &TenantCtx, account: Account, rows: Vec<MsgRow>, action: &MessageAction) -> ApiResult<Plan> {
    let gmail = session::is_gmail(&account);
    let pop = account.protocol == Protocol::Pop3;
    let mut folders: BTreeMap<i64, Option<FolderRow>> = BTreeMap::new();
    let mut plan = Plan { account, snapshots: vec![], local: vec![], remote: vec![], unread: vec![] };
    // (src folder id, dest folder id or -1 for expunge) → uids
    let mut moves: BTreeMap<(i64, i64), Vec<u32>> = BTreeMap::new();
    let mut stores: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
    let mut pop_deletes = vec![];

    let role_folder = |role: FolderRole| -> ApiResult<FolderRow> {
        ctx.store.folder_by_role(&plan_account_id(&rows), role)?.ok_or_else(|| {
            ApiErr::bad_request(format!("No {} folder found on this account", super::store::role_str(role)))
        })
    };

    let flag_change = |f: Flags| -> Option<(Flags, StoreOp, &'static str)> {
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
    };

    let mut store_op: Option<(StoreOp, &'static str)> = None;
    for row in &rows {
        let src = folder_of(&mut folders, ctx, row.folder_id)?
            .ok_or_else(|| ApiErr::internal("message without folder"))?;
        let src_role = src.role();
        let unseen = row.seen == 0;
        match action {
            MessageAction::MarkRead | MessageAction::MarkUnread | MessageAction::Pin | MessageAction::Unpin => {
                let Some((flags, op, flag)) = flag_change(row.flags()) else { continue };
                plan.local.push(Local::Flags { id: row.id, flags });
                if flags.seen != row.flags().seen {
                    plan.unread.push((src.id, if flags.seen { -1 } else { 1 }));
                }
                store_op = Some((op, flag));
                if !pop && row.uid > 0 {
                    stores.entry(src.id).or_default().push(row.uid as u32);
                }
            }
            MessageAction::SetCategory { category, remember_sender } => {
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
                if !pop && !matches!(src_role, FolderRole::Trash | FolderRole::Spam | FolderRole::Drafts) {
                    return Err(ApiErr::bad_request("Permanent delete is only allowed in Trash, Spam or Drafts"));
                }
                plan.local.push(Local::Delete { id: row.id });
                if unseen {
                    plan.unread.push((src.id, -1));
                }
                if pop {
                    pop_deletes.extend(row.pop_uidl.clone());
                } else if row.uid > 0 {
                    moves.entry((src.id, -1)).or_default().push(row.uid as u32);
                }
            }
            MessageAction::Trash if pop => {
                plan.local.push(Local::Delete { id: row.id });
                if unseen {
                    plan.unread.push((src.id, -1));
                }
                pop_deletes.extend(row.pop_uidl.clone());
            }
            _ if pop => return Err(ApiErr::bad_request("POP3 accounts only have an Inbox")),
            MessageAction::Archive if gmail => {
                if src_role == FolderRole::All {
                    continue;
                }
                let all = role_folder(FolderRole::All)?;
                // The message stays in All Mail (a separate cached row): drop this copy.
                plan.local.push(Local::Delete { id: row.id });
                if unseen {
                    plan.unread.push((src.id, -1));
                }
                if row.uid > 0 {
                    moves.entry((src.id, all.id)).or_default().push(row.uid as u32);
                }
            }
            MessageAction::Trash if src_role == FolderRole::Trash => {
                plan.local.push(Local::Delete { id: row.id });
                if unseen {
                    plan.unread.push((src.id, -1));
                }
                if row.uid > 0 {
                    moves.entry((src.id, -1)).or_default().push(row.uid as u32);
                }
            }
            MessageAction::Archive | MessageAction::Trash | MessageAction::Spam | MessageAction::NotSpam | MessageAction::Move { .. } => {
                let dest = match action {
                    MessageAction::Archive => role_folder(FolderRole::Archive)?,
                    MessageAction::Trash => role_folder(FolderRole::Trash)?,
                    MessageAction::Spam => role_folder(FolderRole::Spam)?,
                    MessageAction::NotSpam => role_folder(FolderRole::Inbox)?,
                    MessageAction::Move { folder_id } => {
                        let f = folder_of(&mut folders, ctx, *folder_id)?.ok_or_else(|| ApiErr::not_found("Folder"))?;
                        if f.account_id != row.account_id || f.selectable == 0 {
                            return Err(ApiErr::bad_request("Cannot move messages to that folder"));
                        }
                        f
                    }
                    _ => unreachable!(),
                };
                if dest.id == src.id {
                    continue;
                }
                plan.local.push(Local::Move { id: row.id, dest: dest.id });
                if unseen {
                    plan.unread.push((src.id, -1));
                    plan.unread.push((dest.id, 1));
                }
                folders.insert(dest.id, Some(dest.clone()));
                if row.uid > 0 {
                    moves.entry((src.id, dest.id)).or_default().push(row.uid as u32);
                }
            }
        }
        plan.snapshots.push(row.clone());
    }

    let get = |id: i64| folders.get(&id).cloned().flatten();
    if let Some((op, flag)) = store_op {
        for (fid, uids) in stores {
            if let Some(folder) = get(fid) {
                plan.remote.push(Remote::Store { folder, uids, op, flag });
            }
        }
    }
    for ((src, dest), uids) in moves {
        let Some(folder) = get(src) else { continue };
        if dest < 0 {
            plan.remote.push(Remote::Expunge { folder, uids });
        } else if let Some(dest) = get(dest).or_else(|| ctx.store.folder(dest).ok().flatten()) {
            plan.remote.push(Remote::Move { folder, uids, dest });
        }
    }
    if !pop_deletes.is_empty() {
        plan.remote.push(Remote::PopDelete { uidls: pop_deletes });
    }
    Ok(plan)
}

fn plan_account_id(rows: &[MsgRow]) -> String {
    rows.first().map(|r| r.account_id.clone()).unwrap_or_default()
}

fn apply_local(ctx: &TenantCtx, plan: &Plan) -> super::store::SqlResult<()> {
    let pending = now_ms() + PENDING_MS;
    let mut deletes = vec![];
    for l in &plan.local {
        match l {
            Local::Flags { id, flags } => ctx.store.set_flags(*id, *flags, pending)?,
            Local::Move { id, dest } => ctx.store.move_local(*id, *dest, pending)?,
            Local::Delete { id } => deletes.push(*id),
            Local::Category { id, category, remember_sender } => {
                ctx.store.set_category(*id, *category)?;
                if let Some(email) = remember_sender {
                    ctx.store.set_sender_category(email, *category)?;
                    ctx.store.set_sender_messages_category(email, *category)?;
                }
            }
        }
    }
    ctx.store.delete_messages(&deletes)?;
    for (fid, d) in &plan.unread {
        ctx.store.adjust_folder_unread(*fid, *d)?;
    }
    Ok(())
}

fn revert(ctx: &TenantCtx, plan: &Plan) -> super::store::SqlResult<()> {
    for s in &plan.snapshots {
        ctx.store.restore_message(s)?;
    }
    for (fid, d) in &plan.unread {
        ctx.store.adjust_folder_unread(*fid, -*d)?;
    }
    Ok(())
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
    if plan.account.protocol == Protocol::Pop3 {
        for r in &plan.remote {
            if let Remote::PopDelete { uidls } = r {
                sync::pop3::delete(ctx, &plan.account, &creds, uidls).await?;
            }
        }
        return Ok(());
    }
    let mut c = session::open_imap(ctx, &plan.account, &creds).await?;
    for r in &plan.remote {
        match r {
            Remote::Store { folder, uids, op, flag } => {
                c.select(&folder.raw_path, false, None).await?;
                c.store_flags(&UidSet(uids.clone()), *op, &[flag]).await?;
            }
            Remote::Move { folder, uids, dest } => {
                c.select(&folder.raw_path, false, None).await?;
                c.uid_move(&UidSet(uids.clone()), &dest.raw_path).await?;
            }
            Remote::Expunge { folder, uids } => {
                c.select(&folder.raw_path, false, None).await?;
                c.delete_uids(&UidSet(uids.clone())).await?;
            }
            Remote::PopDelete { .. } => {}
        }
    }
    let _ = c.logout().await;
    Ok(())
}

pub async fn handle(ctx: &Rc<TenantCtx>, req: ActionRequest) -> ApiResult<OkResponse> {
    if req.client_op_id.trim().is_empty() || req.client_op_id.len() > 128 {
        return Err(ApiErr::bad_request("client_op_id is required"));
    }
    if ctx.store.op_result(&req.client_op_id)?.is_some() {
        return Ok(OkResponse { ok: true });
    }
    if req.ids.len() > MAX_IDS {
        return Err(ApiErr::bad_request(format!("At most {MAX_IDS} messages per action")));
    }
    let rows = ctx.store.messages_by_ids(&req.ids)?;
    let mut by_account: BTreeMap<String, Vec<MsgRow>> = BTreeMap::new();
    for r in rows {
        by_account.entry(r.account_id.clone()).or_default().push(r);
    }
    let mut plans = Vec::new();
    for (account_id, rows) in by_account {
        let account = ctx
            .store
            .account_row(&account_id)?
            .and_then(|r| r.account())
            .ok_or_else(|| ApiErr::not_found("Account"))?;
        plans.push(plan_account(ctx, account, rows, &req.action)?);
    }
    // All local effects in one synchronous (atomic) block.
    for plan in &plans {
        apply_local(ctx, plan)?;
    }
    ctx.store.put_op(&req.client_op_id, r#"{"ok":true}"#)?;
    ctx.broadcast_changed();

    let c = ctx.clone();
    ctx.spawn(async move {
        let mut reverted = false;
        for plan in &plans {
            let result = c.env.with_timeout(25_000, execute(&c, plan))
                .await
                .unwrap_or_else(|| Err(SyncError::Net("Mail server timed out".into())));
            match result {
                Ok(()) => {
                    let flag_ids: Vec<i64> = plan
                        .local
                        .iter()
                        .filter_map(|l| match l {
                            Local::Flags { id, .. } => Some(*id),
                            _ => None,
                        })
                        .collect();
                    let _ = c.store.clear_pending(&flag_ids);
                }
                Err(e) => {
                    log::warn!("action failed on {}: {e}; reverting", plan.account.id);
                    let _ = revert(&c, plan);
                    reverted = true;
                }
            }
        }
        if reverted {
            c.broadcast_changed();
        }
    });
    Ok(OkResponse { ok: true })
}
