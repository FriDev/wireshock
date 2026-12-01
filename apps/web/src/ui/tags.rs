use leptos::task::spawn_local;
use leptos::{html, prelude::*};
use wireshock_types::*;

use super::ai_reply::{ModelPicker, PROVIDERS};
use super::icon;
use crate::{api, state::app, sync};

#[component]
pub(super) fn TagsSettings() -> impl IntoView {
    let app = app();
    let current = Memo::new(move |_| app.settings.with(|s| s.tags.clone()));
    let draft = RwSignal::new(current.get_untracked());
    let editing = RwSignal::new(None::<u32>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let stale = move || draft.with(|d| d.revision) != current.with(|s| s.revision);
    Effect::new(move |previous: Option<TagSettings>| {
        let next = current.get();
        if previous.is_none_or(|old| old == draft.get_untracked()) {
            draft.set(next.clone());
        }
        next
    });
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() || stale() {
            return;
        }
        let payload = draft.get_untracked();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = api::send::<_, Settings>("PUT", "/api/settings/tags", &payload).await;
            if let Ok(settings) = &result {
                app.settings.update(|s| {
                    if s.tags.revision <= settings.tags.revision {
                        s.tags = settings.tags.clone();
                    }
                });
            }
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(settings) => {
                    draft.set(settings.tags);
                    editing.set(None);
                    app.toast_ok("Tags saved");
                    sync::pull(app).await;
                }
                Err(err) => {
                    error.set(Some(err.message()));
                    if matches!(err, api::ApiErr::Http { status: 409, .. }) {
                        sync::pull(app).await;
                    }
                }
            }
        });
    };
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Tags"</h2>
            <Show when=move || !app.demo.get() fallback=|| view! {
                <div class="set-card empty-card"><p>"Sign in to create tags."</p></div>
            }>
                <form class="inbox-group-settings" on:submit=save>
                    <section class="set-card ai-settings-card">
                        <div class="assistant-row ai-settings-heading">
                            <h3>"Your tags"</h3>
                            <button type="button" class="btn sm" disabled=move || busy.get() || draft.with(|d| d.tags.len() >= 32)
                                on:click=move |_| draft.update(|d| {
                                    let id = d.next_id;
                                    let Some(next_id) = id.checked_add(1) else { return };
                                    d.next_id = next_id;
                                    d.tags.push(MailTag { id, name: String::new(), emoji: TAG_EMOJIS[0].0.into(),
                                        color: "#5278D4".into(), criteria: String::new() });
                                    editing.set(Some(id));
                                })>{icon("plus")}"New tag"</button>
                        </div>
                        <Show when=move || draft.with(|d| d.tags.is_empty())>
                            <p>"Create a tag to organize related emails across your mailboxes."</p>
                        </Show>
                        <ul class="ai-provider-list">
                            <For each=move || draft.with(|d| d.tags.iter().map(|tag| tag.id).collect::<Vec<_>>())
                                key=|id| *id let:id>
                                <TagEditor id draft editing busy />
                            </For>
                        </ul>
                    </section>
                    <DecisionSettings draft busy />
                    {move || error.get().map(|error| view! { <p class="assistant-error" role="alert">{error}</p> })}
                    <Show when=stale>
                        <p role="status">"Tags changed on another device. Reload them before saving."</p>
                    </Show>
                    <div class="assistant-row inbox-group-actions">
                        <button class="btn primary" type="submit" disabled=move || busy.get() || stale()
                            || draft.get() == current.get() || draft.with(|d| d.tags.iter().any(|tag| tag.name.trim().is_empty()))>
                            {move || if busy.get() { "Saving…" } else { "Save tags" }}
                        </button>
                        <Show when=move || stale() || draft.get() != current.get()>
                            <button class="btn ghost" type="button" disabled=move || busy.get() on:click=move |_| {
                                draft.set(current.get_untracked());
                                editing.set(None);
                                error.set(None);
                            }>{move || if stale() { "Reload tags" } else { "Discard changes" }}</button>
                        </Show>
                    </div>
                </form>
            </Show>
        </section>
    }
}

#[component]
fn TagEditor(
    id: u32,
    draft: RwSignal<TagSettings>,
    editing: RwSignal<Option<u32>>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    let tag = Memo::new(move |_| draft.with(|d| d.tags.iter().find(|tag| tag.id == id).cloned()));
    let remove = RwSignal::new(false);
    let set = move |field: fn(&mut MailTag) -> &mut String, value: String| {
        draft.update(|d| {
            if let Some(tag) = d.tags.iter_mut().find(|tag| tag.id == id) {
                *field(tag) = value;
            }
        });
    };
    view! {
        <li class="inbox-category-row">
            <div class="assistant-row ai-settings-heading">
                {move || tag.get().map(|tag| view! {
                    <TagChip tag=tag is_draft=true />
                })}
                <button class="btn sm" type="button" disabled=move || busy.get()
                    aria-expanded=move || (editing.get() == Some(id)).to_string()
                    on:click=move |_| {
                        editing.update(|active| *active = (*active != Some(id)).then_some(id));
                        remove.set(false);
                    }>{move || if editing.get() == Some(id) { "Done" } else { "Edit" }}</button>
            </div>
            <Show when=move || editing.get() == Some(id)>
                <fieldset class="ai-provider-form inbox-category-editor mail-tag-editor" disabled=move || busy.get()>
                    <label for=format!("tag-name-{id}")>"Name"</label>
                    <input id=format!("tag-name-{id}") maxlength="48" placeholder="e.g. Receipts"
                        prop:value=move || tag.get().map(|t| t.name).unwrap_or_default()
                        on:input=move |ev| set(|t| &mut t.name, event_target_value(&ev)) />
                    <div class="mail-tag-appearance">
                        <label>"Color"
                            <input type="color" prop:value=move || tag.get().map(|t| t.color).unwrap_or_default()
                                on:input=move |ev| set(|t| &mut t.color, event_target_value(&ev)) />
                        </label>
                        <label>"Emoji"
                            <select prop:value=move || tag.get().map(|t| t.emoji).unwrap_or_default()
                                on:change=move |ev| set(|t| &mut t.emoji, event_target_value(&ev))>
                                {TAG_EMOJIS.iter().map(|&(emoji, name)| view! { <option value=emoji>{format!("{emoji} {name}")}</option> }).collect_view()}
                            </select>
                        </label>
                    </div>
                    <label for=format!("tag-criteria-{id}")>"When to apply automatically"</label>
                    <textarea id=format!("tag-criteria-{id}") maxlength="240" rows="2"
                        placeholder="e.g. Order receipts and payment confirmations"
                        prop:value=move || tag.get().map(|t| t.criteria).unwrap_or_default()
                        on:input=move |ev| set(|t| &mut t.criteria, event_target_value(&ev)) />
                    <p>"Leave blank to apply this tag by hand only."</p>
                    <Show when=move || remove.get() fallback=move || view! {
                        <div><button type="button" class="btn sm" on:click=move |_| remove.set(true)>"Delete tag"</button></div>
                    }>
                        <p>"Saving will remove this tag from every email that uses it."</p>
                        <div class="assistant-row">
                            <button type="button" class="btn sm" on:click=move |_| {
                                draft.update(|d| {
                                    d.tags.retain(|tag| tag.id != id);
                                    if d.tags.iter().all(|tag| tag.criteria.trim().is_empty()) {
                                        d.automatic = None;
                                    }
                                });
                                editing.set(None);
                            }>"Remove tag"</button>
                            <button type="button" class="btn ghost sm" on:click=move |_| remove.set(false)>"Cancel"</button>
                        </div>
                    </Show>
                </fieldset>
            </Show>
        </li>
    }
}

#[component]
fn DecisionSettings(draft: RwSignal<TagSettings>, busy: RwSignal<bool>) -> impl IntoView {
    let reload_providers = RwSignal::new(0);
    let providers = LocalResource::new(move || {
        reload_providers.track();
        api::get::<Vec<ReplyProvider>>(PROVIDERS)
    });
    let selected =
        Memo::new(move |_| draft.with(|d| d.automatic.as_ref().map(|a| a.provider_id.clone())));
    let refresh = RwSignal::new(0);
    let discovery = LocalResource::new(move || {
        refresh.track();
        let selected = selected.get();
        async move {
            let id = selected?;
            let result = api::get::<Vec<ReplyModel>>(&format!(
                "{PROVIDERS}/{}/decision-models",
                api::enc(&id)
            ))
            .await;
            Some((id, result))
        }
    });
    let catalog = Signal::derive(move || {
        let (id, result) = discovery.get().flatten()?;
        (selected.get().as_ref() == Some(&id)).then_some(result)
    });
    let model = Signal::derive(move || {
        draft.with(|d| {
            d.automatic
                .as_ref()
                .map(|a| a.model.clone())
                .unwrap_or_default()
        })
    });
    let choose = Callback::new(move |model| {
        draft.update(|d| {
            if let Some(auto) = &mut d.automatic {
                auto.model = model;
            }
        })
    });
    view! {
        <section class="set-card ai-settings-card">
            <h3>"Automatic tagging"</h3>
            <p>"A decision model checks new inbox mail against your tag criteria. When enabled, WireShock sends the sender address, subject and a short preview to your chosen provider."</p>
            {move || match providers.get() {
                None => view! { <p role="status"><super::ai_reply::FlowLoading label="Loading decision providers…" /></p> }.into_any(),
                Some(Err(err)) => view! {
                    <p role="alert">{err.message()}</p>
                    <div><button type="button" class="btn sm" on:click=move |_| reload_providers.update(|n| *n += 1)>"Try again"</button></div>
                }.into_any(),
                Some(Ok(providers)) => {
                    let options: Vec<_> = providers.into_iter().filter_map(|provider| {
                        let kind = ManagedAiProvider::from_endpoint(&provider.endpoint)?;
                        provider.has_key.then_some((provider, kind))
                    }).collect();
                    if options.is_empty() {
                        return view! {
                            <p>"Connect a decision provider to turn on automatic tagging."</p>
                            <div><a class="btn sm" href="#/settings/ai">"Open AI settings"</a></div>
                        }.into_any();
                    }
                    let choices = options.clone();
                    view! {
                        <label for="tag-decision-provider">"Decision provider"</label>
                        <select id="tag-decision-provider" disabled=move || busy.get()
                            prop:value=move || selected.get().unwrap_or_default()
                            on:change=move |ev| {
                                let id = event_target_value(&ev);
                                draft.update(|d| d.automatic = choices.iter().find(|(p, _)| p.id == id)
                                    .map(|(p, kind)| AutoCategorization { provider_id: p.id.clone(), model: kind.decision_model().into() }));
                            }>
                            <option value="">"Off"</option>
                            {options.into_iter().map(|(p, _)| view! { <option value=p.id>{p.name}</option> }).collect_view()}
                        </select>
                        <Show when=move || selected.get().is_some()>
                            <ModelPicker catalog refresh model choose busy label="Decision model" />
                        </Show>
                    }.into_any()
                }
            }}
        </section>
    }
}

#[component]
fn TagChip(tag: MailTag, #[prop(optional)] is_draft: bool) -> impl IntoView {
    view! {
        <span class="tag mail-tag-chip" style:--mail-tag-color=tag.color>
            <span class="mail-tag-emoji" aria-hidden="true">{tag.emoji}</span>
            <span>{if is_draft && tag.name.trim().is_empty() { "New tag".into() } else { tag.name }}</span>
        </span>
    }
}

#[component]
pub(super) fn TagPicker(
    ids: Signal<Vec<MessageId>>,
    #[prop(optional)] show_chips: bool,
    #[prop(optional)] expanded: Option<RwSignal<bool>>,
    #[prop(optional)] close_on_open: Option<RwSignal<bool>>,
) -> impl IntoView {
    let app = app();
    let busy = RwSignal::new(false);
    let open = expanded.unwrap_or_else(|| RwSignal::new(false));
    let trigger = NodeRef::<html::Button>::new();
    let tags = Memo::new(move |_| app.settings.with(|s| s.tags.tags.clone()));
    let counts = Memo::new(move |_| {
        let ids = ids.get();
        app.messages.with(|messages| {
            let mut counts = std::collections::HashMap::new();
            for id in ids {
                if let Some(message) = messages.get(&id) {
                    for tag in &message.tag_ids {
                        *counts.entry(*tag).or_insert(0) += 1;
                    }
                }
            }
            counts
        })
    });
    let change = move |tag_id, apply| {
        if busy.get_untracked() {
            return;
        }
        let mut ids = ids.get_untracked();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let result = sync::assign_tag(app, ids, tag_id, apply).await;
            busy.try_set(false);
            if let Err(err) = result {
                app.toast_err(format!("Couldn't update tags: {err}"));
            }
        });
    };
    view! {
        <div class="mail-tag-picker" class:compact=!show_chips>
            <div class="mail-tag-control" on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                if ev.key() == "Escape" && open.get_untracked() {
                    ev.stop_propagation();
                    open.set(false);
                    if let Some(button) = trigger.get_untracked() { let _ = button.focus(); }
                }
            }>
                <button type="button" node_ref=trigger class=if show_chips { "btn sm mail-tag-trigger" } else { "icon-btn sm mail-tag-trigger" }
                    aria-label="Tag emails" title="Tag emails" aria-expanded=move || open.get().to_string()
                    disabled=move || ids.with(|ids| ids.is_empty())
                    on:click=move |_| {
                        if !open.get_untracked() {
                            if let Some(other) = close_on_open { other.set(false); }
                        }
                        open.update(|open| *open = !*open);
                    }>
                    {icon("tag")}{show_chips.then_some("Tags")}
                </button>
                <Show when=move || open.get()>
                    <div class="menu mail-tag-pop" role="group" aria-label="Email tags">
                        <div class="menu-title">"Apply or remove tags"</div>
                        <Show when=move || !app.online.get()>
                            <p role="status">"Connect to the internet to change tags."</p>
                        </Show>
                        <Show when=move || tags.with(|tags| tags.is_empty())>
                            <p>"Create a tag to get started."</p>
                        </Show>
                        <For each=move || tags.get() key=|tag| (tag.id, tag.name.clone(), tag.color.clone(), tag.emoji.clone()) let:tag>
                            {let id = tag.id;
                            let count = move || counts.with(|c| c.get(&id).copied().unwrap_or(0));
                            let all = move || count() > 0 && count() == ids.with(Vec::len);
                            view! {
                                <button type="button" aria-pressed=move || { if all() { "true" } else if count() > 0 { "mixed" } else { "false" } }
                                    disabled=move || busy.get() || !app.online.get()
                                    on:click=move |_| change(id, !all())>
                                    <span class="mail-tag-icon" style:--mail-tag-color=tag.color aria-hidden="true">{tag.emoji}</span>
                                    <span class="mail-tag-option-name">{tag.name}</span>
                                    {move || if all() { icon("check").into_any() } else if count() > 0 { view! { <small aria-hidden="true">"Some"</small> }.into_any() } else { ().into_any() }}
                                </button>
                            }}
                        </For>
                        <a class="btn ghost sm" href="#/settings/tags">{move || if tags.with(|tags| tags.is_empty()) { "Create tags" } else { "Manage tags" }}</a>
                    </div>
                </Show>
            </div>
            {show_chips.then(|| view! {
                {move || tags.get().into_iter().filter(|tag| counts.with(|c| c.contains_key(&tag.id)))
                    .map(|tag| view! { <TagChip tag /> }).collect_view()}
            })}
        </div>
    }
}
