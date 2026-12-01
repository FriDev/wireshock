use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wireshock_types::{
    AutoCategorization, Category, InboxGroup, InboxGrouping, ManagedAiProvider, ReplyModel,
    ReplyProvider, Settings,
};

use super::ai_reply::{ModelPicker, PROVIDERS};
use crate::{api, state::app, sync};

#[component]
pub(super) fn CategoriesSettings() -> impl IntoView {
    let app = app();
    let current = Memo::new(move |_| app.settings.with(|s| s.inbox_grouping.clone()));
    let draft = RwSignal::new(current.get_untracked());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let editing = RwSignal::new(None::<Category>);
    let removing = RwSignal::new(None::<Category>);
    let dirty = Signal::derive(move || draft.get() != current.get());
    let stale = Signal::derive(move || draft.with(|d| d.revision) != current.with(|c| c.revision));
    Effect::new(move |previous: Option<InboxGrouping>| {
        let next = current.get();
        if previous
            .as_ref()
            .is_none_or(|old| *old == draft.get_untracked())
        {
            draft.set(next.clone());
        }
        next
    });

    let reload_providers = RwSignal::new(0);
    let providers = LocalResource::new(move || {
        reload_providers.track();
        let demo = app.demo.get();
        async move {
            if demo {
                Ok(vec![])
            } else {
                api::get::<Vec<ReplyProvider>>(PROVIDERS).await
            }
        }
    });
    let selected =
        Memo::new(move |_| draft.with(|d| d.automatic.as_ref().map(|a| a.provider_id.clone())));
    let refresh_models = RwSignal::new(0);
    let discovery = LocalResource::new(move || {
        refresh_models.track();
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
            if let Some(automatic) = &mut d.automatic {
                automatic.model = model;
            }
        });
    });
    let reset = move || {
        draft.set(current.get_untracked());
        editing.set(None);
        removing.set(None);
        error.set(None);
    };
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() || stale.get_untracked() || removing.get_untracked().is_some() {
            return;
        }
        let payload = draft.get_untracked();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result =
                api::send::<_, Settings>("PUT", "/api/settings/inbox-grouping", &payload).await;
            if let Ok(settings) = &result {
                app.settings.update(|s| {
                    if s.inbox_grouping.revision <= settings.inbox_grouping.revision {
                        s.inbox_grouping = settings.inbox_grouping.clone();
                    }
                });
            }
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(settings) => {
                    draft.set(settings.inbox_grouping);
                    editing.set(None);
                    app.toast_ok("Inbox categories saved");
                    sync::pull(app).await;
                }
                Err(err) => {
                    let changed = matches!(err, api::ApiErr::Http { status: 409, .. });
                    error.set(Some(err.message()));
                    if changed {
                        sync::pull(app).await;
                    }
                }
            }
        });
    };
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Inbox categories"</h2>
            <Show when=move || !app.demo.get() fallback=|| view! {
                <div class="set-card empty-card"><p>"Inbox categories are available in a signed-in mailbox."</p></div>
            }>
                <form class="inbox-group-settings" on:submit=save>
                    <section class="set-card ai-settings-card" aria-labelledby="inbox-groups-title">
                        <div class="assistant-row ai-settings-heading">
                            <h3 id="inbox-groups-title">"Categories"</h3>
                            <button type="button" class="btn sm" disabled=move || busy.get() || draft.with(|d| d.groups.len() >= 16)
                                on:click=move |_| {
                                    let id = draft.with_untracked(|d| d.next_id);
                                    let Some(next_id) = id.checked_add(1) else { return };
                                    let category = Category::Custom(id);
                                    draft.update(|d| {
                                        d.next_id = next_id;
                                        d.groups.push(InboxGroup { category, name: String::new(), description: String::new() });
                                    });
                                    editing.set(Some(category));
                                    removing.set(None);
                                }>"Add category"</button>
                        </div>
                        <p>"Categories group messages in the Smart Inbox. Messages from deleted categories return to the main inbox."</p>
                        <Show when=move || draft.with(|d| d.groups.is_empty())>
                            <p>"No categories. All mail appears in the main inbox."</p>
                        </Show>
                        <ul class="ai-provider-list">
                            <For each=move || draft.with(|d| d.groups.iter().map(|g| g.category).collect::<Vec<_>>())
                                key=|category| *category
                                children=move |category| view! { <CategoryRow category draft busy editing removing /> } />
                        </ul>
                    </section>
                    <section class="set-card ai-settings-card" aria-labelledby="auto-categories-title">
                        <h3 id="auto-categories-title">"Automatic categorization"</h3>
                        <p>"When enabled, WireShock sends the sender address, subject and a short preview of new inbox mail to your provider. Sender rules take priority."</p>
                        {move || match providers.get() {
                            None => view! { <p role="status"><super::ai_reply::FlowLoading label="Loading AI providers…" /></p> }.into_any(),
                            Some(Err(err)) => view! {
                    <p role="alert">{err.message()}</p>
                    <div><button type="button" class="btn sm" on:click=move |_| reload_providers.update(|n| *n += 1)>"Try again"</button></div>
                }.into_any(),
                            Some(Ok(providers)) => {
                                let options = providers.into_iter().filter_map(|provider| {
                                    let kind = ManagedAiProvider::from_endpoint(&provider.endpoint)?;
                                    provider.has_key.then_some((provider, kind))
                                }).collect::<Vec<_>>();
                                if options.is_empty() {
                                    view! {
                                        <p>"Connect OpenCode Go or OpenRouter to use a decision model."</p>
                                        <div><a class="btn sm" href="#/settings/ai">"Open AI settings"</a></div>
                                    }.into_any()
                                } else {
                                    let choices = options.clone();
                                    view! {
                                        <label for="inbox-decision-provider">"Decision provider"</label>
                                        <select id="inbox-decision-provider" disabled=move || busy.get()
                                            prop:value=move || selected.get().unwrap_or_default()
                                            on:change=move |ev| {
                                                let id = event_target_value(&ev);
                                                let config = choices.iter().find(|(p, _)| p.id == id).map(|(p, kind)| {
                                                    AutoCategorization { provider_id: p.id.clone(), model: kind.decision_model().into() }
                                                });
                                                draft.update(|d| d.automatic = config);
                                            }>
                                            <option value="">"Off"</option>
                                            {options.into_iter().map(|(p, _)| view! { <option value=p.id>{p.name}</option> }).collect_view()}
                                        </select>
                                        <Show when=move || selected.get().is_some()>
                                            <ModelPicker catalog refresh=refresh_models model choose busy label="Decision model" />
                                        </Show>
                                    }.into_any()
                                }
                            }
                        }}
                    </section>
                    {move || error.get().map(|error| view! { <p role="alert" class="assistant-error">{error}</p> })}
                    <Show when=move || stale.get()>
                        <p role="status">"These settings changed on another device. Reload to make further edits."</p>
                    </Show>
                    <div class="assistant-row inbox-group-actions">
                        <button type="submit" class="btn primary" disabled=move || busy.get() || !dirty.get()
                            || stale.get() || removing.get().is_some()
                            || draft.with(|d| d.groups.iter().any(|g| g.name.trim().is_empty()))>
                            {move || if busy.get() { "Saving…" } else { "Save changes" }}
                        </button>
                        <Show when=move || dirty.get() || stale.get()>
                            <button type="button" class="btn ghost" disabled=move || busy.get()
                                on:click=move |_| reset()>{move || if stale.get() { "Reload settings" } else { "Discard changes" }}</button>
                        </Show>
                    </div>
                </form>
            </Show>
        </section>
    }
}

#[component]
fn CategoryRow(
    category: Category,
    draft: RwSignal<InboxGrouping>,
    busy: RwSignal<bool>,
    editing: RwSignal<Option<Category>>,
    removing: RwSignal<Option<Category>>,
) -> impl IntoView {
    let group = Memo::new(move |_| {
        draft.with(|d| d.groups.iter().find(|g| g.category == category).cloned())
    });
    let update = move |name: bool, value: String| {
        draft.update(|d| {
            if let Some(group) = d.groups.iter_mut().find(|g| g.category == category) {
                if name {
                    group.name = value;
                } else {
                    group.description = value;
                }
            }
        })
    };
    let name_input = NodeRef::<html::Input>::new();
    Effect::new(move |_| {
        if editing.get() == Some(category) {
            if let Some(input) = name_input.get() {
                let _ = input.focus();
            }
        }
    });
    let name_id = format!("inbox-category-name-{}", category.key());
    let description_id = format!("inbox-category-description-{}", category.key());
    view! {
        <li class="inbox-category-row">
            <div class="ai-provider-row">
                <div>
                    <strong>{move || group.get().map(|g| if g.name.is_empty() { "New category".into() } else { g.name })}</strong>
                    <p>{move || group.get().map(|g| g.description)}</p>
                </div>
                <button type="button" class="btn ghost sm" disabled=move || busy.get()
                    aria-expanded=move || (editing.get() == Some(category)).to_string()
                    on:click=move |_| {
                        editing.update(|active| *active = (*active != Some(category)).then_some(category));
                        removing.set(None);
                    }>{move || if editing.get() == Some(category) { "Done" } else { "Edit" }}</button>
            </div>
            <Show when=move || editing.get() == Some(category)>
                <div class="ai-provider-form inbox-category-editor">
                    <label for=name_id.clone()>"Name"</label>
                    <input node_ref=name_input id=name_id.clone() maxlength="48" disabled=move || busy.get()
                        prop:value=move || group.get().map(|g| g.name).unwrap_or_default()
                        on:input=move |ev| update(true, event_target_value(&ev)) />
                    <label for=description_id.clone()>"Description for the decision model"</label>
                    <textarea id=description_id.clone() rows="2" maxlength="240" disabled=move || busy.get()
                        prop:value=move || group.get().map(|g| g.description).unwrap_or_default()
                        on:input=move |ev| update(false, event_target_value(&ev)) />
                    <Show when=move || removing.get() != Some(category)>
                        <div><button type="button" class="btn ghost sm danger-text" disabled=move || busy.get()
                            on:click=move |_| removing.set(Some(category))>"Delete category"</button></div>
                    </Show>
                    <Show when=move || removing.get() == Some(category)>
                        <div class="assistant-row">
                            <p>"Delete this category when you save?"</p>
                            <button type="button" class="btn sm danger-text" on:click=move |_| {
                                draft.update(|d| {
                                    d.groups.retain(|g| g.category != category);
                                    if d.groups.is_empty() { d.automatic = None; }
                                });
                                editing.set(None);
                                removing.set(None);
                            }>"Delete"</button>
                            <button type="button" class="btn ghost sm" on:click=move |_| removing.set(None)>"Cancel"</button>
                        </div>
                    </Show>
                </div>
            </Show>
        </li>
    }
}
