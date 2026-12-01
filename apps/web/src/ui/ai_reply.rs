use leptos::html;
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;
use wireshock_types::{
    DraftRevision, GenerateReply, GeneratedReply, ManagedAiProvider, MessageId, ReplyModel,
    ReplyPrompt, ReplyProvider, SaveReplyProvider,
};

use crate::api;
use crate::state::app;

pub(super) const PROVIDERS: &str = "/api/assistant/reply-providers";
const REPLY_PROMPT: &str = "/api/assistant/reply-prompt";
const PRESETS: &[(&str, &str)] = &[
    ("OpenCode Go", ManagedAiProvider::OpenCodeGo.chat_base()),
    ("OpenRouter", ManagedAiProvider::OpenRouter.chat_base()),
    ("OpenCode", "https://opencode.ai/inference/openai/v1"),
    ("OpenAI", "https://api.openai.com/v1"),
    ("Groq", "https://api.groq.com/openai/v1"),
    ("Mistral", "https://api.mistral.ai/v1"),
    ("DeepSeek", "https://api.deepseek.com/v1"),
    ("xAI", "https://api.x.ai/v1"),
];

#[derive(Clone, Copy)]
pub(super) struct ReplyModelChoice(pub RwSignal<Option<(String, String)>>);

pub(super) type ModelDiscovery = Option<Result<Vec<ReplyModel>, api::ApiErr>>;

async fn discover(provider: &ReplyProvider) -> Result<Vec<ReplyModel>, api::ApiErr> {
    api::get(&format!(
        "{PROVIDERS}/{}/models?endpoint={}",
        api::enc(&provider.id),
        api::enc(&provider.endpoint)
    ))
    .await
}

#[derive(Clone, Copy, PartialEq)]
enum DraftAction {
    Generate,
    Regenerate,
    Revise,
}

#[component]
pub(super) fn FlowLoading(label: &'static str) -> impl IntoView {
    view! {
        <span class="ai-draft-loading">
            <span class="ai-draft-spinner" aria-hidden="true"></span>
            {label}
        </span>
    }
}

#[component]
pub(super) fn DraftAssistant(
    message_id: Option<MessageId>,
    on_insert: Callback<GeneratedReply>,
    on_settings: Callback<()>,
) -> impl IntoView {
    let choice = expect_context::<ReplyModelChoice>().0;
    let provider_attempt = RwSignal::new(0);
    let provider_list = LocalResource::new(move || {
        let attempt = provider_attempt.get();
        async move { (attempt, api::get::<Vec<ReplyProvider>>(PROVIDERS).await) }
    });
    let providers = Signal::derive(move || {
        let attempt = provider_attempt.get();
        provider_list.get().filter(|(id, _)| *id == attempt).map(|(_, result)| result)
    });
    let selected = RwSignal::new(choice.get_untracked().map(|(id, _)| id).unwrap_or_default());
    let active = move || {
        let providers = providers.get()?.ok()?;
        let id = selected.get();
        providers
            .iter()
            .find(|p| p.id == id)
            .or_else(|| providers.first())
            .cloned()
    };
    let model = Signal::derive(move || {
        let Some(provider) = active() else {
            return String::new();
        };
        choice
            .get()
            .filter(|(id, _)| *id == provider.id)
            .map(|(_, model)| model)
            .unwrap_or(provider.model)
    });
    let choose = Callback::new(move |model| {
        if let Some(provider) = active() {
            choice.set(Some((provider.id, model)));
        }
    });
    let refresh = RwSignal::new(0);
    let discovery = LocalResource::new(move || {
        let attempt = refresh.get();
        let provider = active();
        async move {
            let provider = provider?;
            Some((provider.id.clone(), attempt, discover(&provider).await))
        }
    });
    let catalog = Signal::derive(move || {
        let provider = active()?;
        let attempt = refresh.get();
        discovery
            .get()
            .flatten()
            .filter(|(id, request, _)| *id == provider.id && *request == attempt)
            .map(|(_, _, result)| result)
    });
    let pending = RwSignal::new(None::<DraftAction>);
    let busy = Signal::derive(move || pending.get().is_some());
    let error = RwSignal::new(None::<String>);
    let preview = RwSignal::new(None::<GeneratedReply>);
    let editing_setup = RwSignal::new(true);
    let review_heading = NodeRef::<html::H4>::new();
    Effect::new(move |_| {
        if let Some(heading) = review_heading.get() {
            if heading.offset_width() > 0 {
                let _ = heading.focus();
            }
        }
    });
    let context = RwSignal::new(String::new());
    let instructions = RwSignal::new(String::new());
    let is_reply = message_id.is_some();
    let can_generate = move || {
        !busy.get() && !model.get().trim().is_empty()
            && (is_reply || !context.with(|notes| notes.trim().is_empty()))
    };
    let generate = move |action: DraftAction| {
        let Some(provider) = active() else { return };
        let model = model.get_untracked().trim().to_string();
        if !can_generate() {
            return;
        }
        let revision = match action {
            DraftAction::Generate => None,
            DraftAction::Regenerate | DraftAction::Revise => {
                let Some(draft) = preview.get_untracked() else { return };
                let instructions = match action {
                    DraftAction::Regenerate => "Write a fresh alternative to the supplied draft. Use the original context and notes, and vary the phrasing without changing the facts or intent.".into(),
                    _ => instructions.get_untracked().trim().to_string(),
                };
                if instructions.is_empty() {
                    return;
                }
                Some(DraftRevision { draft, instructions })
            }
        };
        let context = context.with_untracked(|notes| {
            let notes = notes.trim();
            (!notes.is_empty()).then(|| notes.to_owned())
        });
        pending.set(Some(action));
        error.set(None);
        spawn_local(async move {
            let result = api::post::<_, GeneratedReply>(
                "/api/assistant/generate-reply",
                &GenerateReply {
                    message_id,
                    provider_id: Some(provider.id),
                    endpoint: provider.endpoint,
                    model: Some(model),
                    context,
                    revision,
                },
            )
            .await;
            if pending.try_set(None).is_some() {
                return;
            }
            match result {
                Ok(draft) => {
                    preview.set(Some(draft));
                    if action != DraftAction::Regenerate {
                        instructions.set(String::new());
                    }
                    editing_setup.set(false);
                }
                Err(err) => error.set(Some(err.message())),
            }
        });
    };
    view! {
        <section class="compose-ai-controls" aria-label="AI draft assistant">
            <div role="status" class="ai-draft-status" class:sr-only=move || !busy.get()>
                {move || pending.get().map(|action| {
                    let label = match action {
                        DraftAction::Generate if is_reply => "Generating reply…",
                        DraftAction::Generate => "Generating email…",
                        DraftAction::Regenerate => "Regenerating draft…",
                        DraftAction::Revise => "Revising draft…",
                    };
                    view! { <FlowLoading label /> }
                })}
            </div>
            <Show when=move || editing_setup.get()>
                {move || match providers.get() {
                    None => view! { <p role="status"><FlowLoading label="Loading AI providers…" /></p> }.into_any(),
                    Some(Err(err)) => view! { <p role="alert">{err.message()}</p>
                        <button type="button" class="btn sm" on:click=move |_| provider_attempt.update(|n| *n += 1)>"Retry"</button>
                    }.into_any(),
                    Some(Ok(items)) if items.is_empty() => view! {
                        <p>"Add a provider to draft emails with AI."</p>
                        <button type="button" class="btn sm" on:click=move |_| on_settings.run(())>"Open AI settings"</button>
                    }.into_any(),
                    Some(Ok(items)) => {
                        let choices = items.clone();
                        let show_provider = items.len() > 1;
                        let picker = NodeRef::<html::Details>::new();
                        let summary = NodeRef::<html::Summary>::new();
                        let choose_model = Callback::new(move |value| {
                            choose.run(value);
                            if let Some(details) = picker.get_untracked() {
                                let _ = details.remove_attribute("open");
                            }
                            if let Some(summary) = summary.get_untracked() {
                                let _ = summary.focus();
                            }
                        });
                        view! {
                            <details class="compose-ai-models" node_ref=picker>
                                <summary node_ref=summary>
                                    {move || {
                                        let provider = active().map(|p| p.name).unwrap_or_default();
                                        let model = model.get();
                                        let model = if model.is_empty() { "Choose a model" } else { &model };
                                        format!("{provider} · {model}")
                                    }}
                                </summary>
                                <div class="compose-ai-model-panel">
                                    {show_provider.then(|| view! {
                                        <div class="compose-ai-provider-row">
                                            <label for="compose-ai-provider">"Provider"</label>
                                            <select id="compose-ai-provider" disabled=move || busy.get()
                                                prop:value=move || active().map(|p| p.id).unwrap_or_default()
                                                on:change=move |ev| {
                                                    let id = event_target_value(&ev);
                                                    let fallback = choices.iter().find(|p| p.id == id).map(|p| p.model.clone()).unwrap_or_default();
                                                    selected.set(id.clone());
                                                    choice.set(Some((id, fallback)));
                                                    error.set(None);
                                                }>
                                                {items.into_iter().map(|provider| view! {
                                                    <option value=provider.id>{provider.name}</option>
                                                }).collect_view()}
                                            </select>
                                        </div>
                                    })}
                                    <ModelPicker catalog refresh model choose busy label="Model" search_choose=choose_model />
                                </div>
                            </details>
                            <label for="compose-ai-context">
                                {if is_reply { "Additional context (optional)" } else { "What should the email say?" }}
                            </label>
                            <textarea id="compose-ai-context" rows="2" maxlength="8000" disabled=move || busy.get()
                                placeholder=if is_reply { "Add details, talking points, or a preferred tone." }
                                    else { "Include the purpose, key details, and tone." }
                                prop:value=move || context.get()
                                on:input=move |ev| context.set(event_target_value(&ev)) />
                            <p>{move || active().map(|p| {
                                let host = p.endpoint.strip_prefix("https://").unwrap_or(&p.endpoint).split('/').next().unwrap_or_default();
                                let details = if !is_reply {
                                    "your notes"
                                } else if context.with(|notes| notes.trim().is_empty()) {
                                    "recent thread text"
                                } else {
                                    "recent thread text and your notes"
                                };
                                format!("Generating shares {details} with {host}.")
                            })}</p>
                            <div class="assistant-row">
                                <button type="button" class="btn primary sm" on:click=move |_| generate(DraftAction::Generate)
                                    disabled=move || !can_generate()>
                                    {if is_reply { "Generate reply" } else { "Generate email" }}
                                </button>
                                <Show when=move || preview.with(Option::is_some)>
                                    <button type="button" class="btn sm" disabled=move || busy.get()
                                        on:click=move |_| {
                                            error.set(None);
                                            editing_setup.set(false);
                                        }>"Back to draft"</button>
                                </Show>
                            </div>
                        }.into_any()
                    },
                }}
            </Show>
            <Show when=move || !editing_setup.get()>
                {move || preview.get().map(|draft| view! {
                    <div class="compose-ai-preview" aria-busy=move || busy.get().to_string()>
                        <div class="assistant-row">
                            <h4 node_ref=review_heading tabindex="-1">"Generated draft"</h4>
                            <button type="button" class="btn ghost sm" disabled=move || busy.get()
                                on:click=move |_| {
                                    error.set(None);
                                    editing_setup.set(true);
                                }>"Draft settings"</button>
                        </div>
                        {draft.subject.clone().map(|subject| view! { <strong>{subject}</strong> })}
                        <p class="compose-ai-draft-text">{draft.text.clone()}</p>
                        <label for="compose-ai-revision">"What would you like to change?"</label>
                        <textarea id="compose-ai-revision" rows="2" maxlength="4000"
                            placeholder="For example, make it shorter."
                            disabled=move || busy.get()
                            prop:value=move || instructions.get()
                            on:input=move |ev| instructions.set(event_target_value(&ev)) />
                        <div class="assistant-row">
                            <button type="button" class="btn sm" on:click=move |_| generate(DraftAction::Revise)
                                disabled=move || !can_generate() || instructions.with(|text| text.trim().is_empty())>
                                "Revise draft"
                            </button>
                            <button type="button" class="btn sm" disabled=move || !can_generate()
                                on:click=move |_| generate(DraftAction::Regenerate)>
                                {super::icon("refresh")}"Regenerate"
                            </button>
                            <button type="button" class="btn primary sm" disabled=move || busy.get()
                                on:click=move |_| on_insert.run(draft.clone())>"Insert draft"</button>
                        </div>
                    </div>
                })}
            </Show>
            {move || error.get().map(|value| view! { <p role="alert" class="assistant-error">{value}</p> })}
        </section>
    }
}

#[derive(Clone, PartialEq)]
enum ProviderEditor {
    Add,
    Edit(String),
}

#[component]
pub(super) fn AiSettings() -> impl IntoView {
    let app = app();
    let refresh = RwSignal::new(0);
    let editing = RwSignal::new(None::<ProviderEditor>);
    let providers = LocalResource::new(move || {
        refresh.track();
        api::get::<Vec<ReplyProvider>>(PROVIDERS)
    });
    let saved = Callback::new(move |provider: ReplyProvider| {
        editing.set(Some(ProviderEditor::Edit(provider.id)));
        refresh.update(|n| *n += 1);
    });
    let removed = Callback::new(move |()| {
        editing.set(None);
        refresh.update(|n| *n += 1);
    });
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"AI"</h2>
            <Show when=move || !app.demo.get() fallback=|| view! { <div class="set-card empty-card"><p>"AI settings are available in a signed-in mailbox."</p></div> }>
                <section class="set-card ai-settings-card" aria-labelledby="ai-providers-title">
                    <div class="assistant-row ai-settings-heading">
                        <h3 id="ai-providers-title">"AI providers"</h3>
                        <button type="button" class="btn primary sm"
                            on:click=move |_| editing.set(Some(ProviderEditor::Add))>"Add provider"</button>
                    </div>
                    {move || match providers.get() {
                        None => view! { <p role="status"><FlowLoading label="Loading providers…" /></p> }.into_any(),
                        Some(Err(err)) => view! {
                            <p role="alert">{err.message()}</p>
                            <button type="button" class="btn sm" on:click=move |_| refresh.update(|n| *n += 1)>"Retry"</button>
                        }.into_any(),
                        Some(Ok(items)) => {
                            let current = editing.get();
                            let configured = match &current {
                                Some(ProviderEditor::Edit(id)) => items.iter().find(|p| &p.id == id).cloned(),
                                _ => None,
                            };
                            let rows = items.into_iter().map(|provider| {
                                let id = provider.id;
                                view! {
                                    <li class="ai-provider-row">
                                        <div><strong>{provider.name}</strong><p>{
                                            if ManagedAiProvider::from_endpoint(&provider.endpoint).is_some() {
                                                "Decision models available".into()
                                            } else {
                                                provider.endpoint
                                            }
                                        }</p></div>
                                        <button type="button" class="btn ghost sm"
                                            on:click=move |_| editing.set(Some(ProviderEditor::Edit(id.clone())))>"Edit"</button>
                                    </li>
                                }
                            }).collect_view();
                            view! {
                                {if rows.is_empty() { view! { <p>"No AI providers added."</p> }.into_any() }
                                 else { view! { <ul class="ai-provider-list">{rows}</ul> }.into_any() }}
                                {current.map(|_| view! { <ProviderForm configured saved removed
                                    on_cancel=Callback::new(move |()| editing.set(None)) /> })}
                            }.into_any()
                        }
                    }}
                </section>
                <ReplyPromptSettings />
                <div class="set-card">
                    <div class="set-row">
                        <div class="set-text">
                            <span class="set-label">"Automatic categorization"</span>
                            <p>"Choose a decision model in Inbox categories."</p>
                        </div>
                        <a class="btn sm" href="#/settings/categories">"Inbox categories"</a>
                    </div>
                </div>
                <super::assistant::AgentConnections />
            </Show>
        </section>
    }
}

#[component]
fn ReplyPromptSettings() -> impl IntoView {
    let refresh = RwSignal::new(0);
    let resource = LocalResource::new(move || {
        refresh.track();
        api::get::<ReplyPrompt>(REPLY_PROMPT)
    });
    view! {
        <section class="set-card ai-settings-card" aria-labelledby="reply-prompt-label">
            <h3 id="reply-prompt-label">"Reply instructions"</h3>
            {move || match resource.get() {
                None => view! { <p role="status"><FlowLoading label="Loading reply instructions…" /></p> }.into_any(),
                Some(Err(err)) => view! {
                    <p role="alert">{err.message()}</p>
                    <button type="button" class="btn sm" on:click=move |_| refresh.update(|n| *n += 1)>"Retry"</button>
                }.into_any(),
                Some(Ok(prompt)) => view! { <ReplyPromptForm prompt /> }.into_any(),
            }}
        </section>
    }
}

#[component]
fn ReplyPromptForm(prompt: ReplyPrompt) -> impl IntoView {
    let saved = RwSignal::new(prompt.instructions.clone());
    let instructions = RwSignal::new(prompt.instructions);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let status = RwSignal::new("");
    let save = move |instructions_to_save: String| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        status.set("");
        spawn_local(async move {
            let result = api::send::<_, ReplyPrompt>("PUT", REPLY_PROMPT, &ReplyPrompt {
                instructions: instructions_to_save,
            }).await;
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(prompt) => {
                    instructions.set(prompt.instructions.clone());
                    saved.set(prompt.instructions);
                    status.set("Reply instructions saved.");
                }
                Err(err) => error.set(Some(err.message())),
            }
        });
    };
    view! {
        <label for="ai-reply-prompt">"System prompt for generated replies"</label>
        <textarea id="ai-reply-prompt" rows="5" maxlength="4000" disabled=move || busy.get()
            prop:value=move || instructions.get()
            on:input=move |ev| {
                status.set("");
                instructions.set(event_target_value(&ev));
            } />
        <div class="assistant-row">
            <button type="button" class="btn primary sm"
                disabled=move || busy.get() || instructions.get() == saved.get()
                on:click=move |_| save(instructions.get_untracked())>"Save instructions"</button>
            <button type="button" class="btn ghost sm" disabled=move || busy.get()
                on:click=move |_| save(String::new())>"Restore default"</button>
        </div>
        <p role="status">{move || status.get()}</p>
        {move || error.get().map(|message| view! { <p role="alert" class="assistant-error">{message}</p> })}
    }
}

#[component]
pub(super) fn ModelPicker(
    catalog: Signal<ModelDiscovery>,
    refresh: RwSignal<i32>,
    model: Signal<String>,
    choose: Callback<String>,
    #[prop(into)] busy: Signal<bool>,
    label: &'static str,
    #[prop(optional)] search_choose: Option<Callback<String>>,
) -> impl IntoView {
    view! {
        <div class="ai-model-picker">
            {move || {
                let result = catalog.get();
                let loading = result.is_none();
                let refresh_button = view! {
                    <button type="button" class="icon-btn" title="Refresh models" aria-label="Refresh models"
                        disabled=move || busy.get() || loading
                        on:click=move |_| refresh.update(|n| *n += 1)>{super::icon("refresh")}</button>
                };
                if let (Some(choose), Some(Ok(options))) = (search_choose, &result) {
                    if !options.is_empty() {
                        return view! {
                            <SearchableModels options=options.clone() model choose busy
                                refresh_button=refresh_button.into_any() />
                        }.into_any();
                    }
                }
                view! {
                    <div class="assistant-row">
                        <label for="ai-reply-model">{label}</label>
                        {refresh_button}
                    </div>
                    {match result {
                        Some(Ok(options)) if !options.is_empty() => view! {
                            <ModelOptions options model choose busy />
                        }.into_any(),
                        result => {
                            let text = match result {
                                None => String::new(),
                                Some(Ok(_)) => "Your provider returned no compatible models. Enter a model ID.".into(),
                                Some(Err(err)) => format!("{} Enter a model ID or refresh the list.", err.message()),
                            };
                            view! {
                                <p role="status">
                                    {if loading {
                                        view! { <FlowLoading label="Loading models…" /> }.into_any()
                                    } else { text.into_any() }}
                                </p>
                                <input id="ai-reply-model" type="text" maxlength="200" autocomplete="off" spellcheck="false"
                                    placeholder="Model ID" disabled=move || busy.get()
                                    prop:value=move || model.get()
                                    on:input=move |ev| choose.run(event_target_value(&ev)) />
                            }.into_any()
                        }
                    }}
                }.into_any()
            }}
        </div>
    }
}

#[component]
fn SearchableModels(
    options: Vec<ReplyModel>,
    model: Signal<String>,
    choose: Callback<String>,
    busy: Signal<bool>,
    refresh_button: AnyView,
) -> impl IntoView {
    let options = StoredValue::new(options);
    let query = RwSignal::new(String::new());
    view! {
        <div class="compose-ai-model-search">
            <input type="search" aria-label="Search models" placeholder="Search models"
                autocomplete="off" spellcheck="false" disabled=move || busy.get()
                on:input=move |ev| query.set(event_target_value(&ev).trim().to_lowercase()) />
            {refresh_button}
        </div>
        <div class="compose-ai-model-results" role="group" aria-label="Available models">
            {move || {
                let query = query.get();
                let matches = options.with_value(|all| all.iter().filter(|option| model_matches(option, &query))
                    .map(|option| {
                        let id = option.id.clone();
                        let label = model_label(option);
                        let value = id.clone();
                        view! {
                            <button type="button" class="btn ghost sm" disabled=move || busy.get()
                                aria-pressed=move || (model.get() == id).to_string()
                                on:click=move |_| choose.run(value.clone())>{label}</button>
                        }
                    }).collect_view());
                if matches.is_empty() {
                    view! { <p role="status">"No matching models."</p> }.into_any()
                } else {
                    matches.into_any()
                }
            }}
        </div>
    }
}

fn model_matches(option: &ReplyModel, query: &str) -> bool {
    query.is_empty()
        || option.id.to_lowercase().contains(query)
        || option.name.as_ref().is_some_and(|name| name.to_lowercase().contains(query))
}

fn model_label(option: &ReplyModel) -> String {
    option.name.as_ref().filter(|name| **name != option.id)
        .map(|name| format!("{name} · {}", option.id))
        .unwrap_or_else(|| option.id.clone())
}

#[component]
fn ModelOptions(
    options: Vec<ReplyModel>,
    model: Signal<String>,
    choose: Callback<String>,
    busy: Signal<bool>,
) -> impl IntoView {
    let searchable = options.len() > 12;
    let options = StoredValue::new(options);
    let query = RwSignal::new(String::new());
    view! {
        {searchable.then(|| view! {
            <input class="ai-model-search" type="search" aria-label="Filter models" placeholder="Filter models"
                autocomplete="off" spellcheck="false" disabled=move || busy.get()
                on:input=move |ev| query.set(event_target_value(&ev).trim().to_lowercase()) />
        })}
        <select id="ai-reply-model" disabled=move || busy.get()
            on:change=move |ev| choose.run(event_target_value(&ev))>
            <option value="" disabled prop:selected=move || model.get().is_empty()>"Choose a model"</option>
            {move || {
                let current = model.get();
                let q = query.get();
                options.with_value(|all| {
                    let custom = (!current.is_empty() && !all.iter().any(|option| option.id == current))
                        .then(|| view! { <option value=current.clone() selected>{current.clone()}</option> });
                    let visible = all.iter().filter(|option| option.id == current || model_matches(option, &q))
                        .map(|option| {
                            let id = option.id.clone();
                            let selected = id == current;
                            let label = model_label(option);
                            view! { <option value=id selected=selected>{label}</option> }
                        }).collect_view();
                    (custom, visible)
                })
            }}
        </select>
    }
}

fn provider_base(value: &str) -> &str {
    value
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/chat/completions")
}

#[component]
fn ProviderForm(
    configured: Option<ReplyProvider>,
    saved: Callback<ReplyProvider>,
    removed: Callback<()>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let app = app();
    let name = RwSignal::new(
        configured
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_default(),
    );
    let endpoint = RwSignal::new(
        configured
            .as_ref()
            .map(|p| p.endpoint.clone())
            .unwrap_or_default(),
    );
    let model = RwSignal::new(
        configured
            .as_ref()
            .map(|p| p.model.clone())
            .unwrap_or_default(),
    );
    let current_endpoint = endpoint.get_untracked();
    let initial_preset = ManagedAiProvider::from_endpoint(&current_endpoint).map_or_else(
        || PRESETS.iter().find(|(_, url)| *url == provider_base(&current_endpoint)).map_or("", |(_, url)| *url),
        ManagedAiProvider::chat_base,
    );
    let preset = RwSignal::new(initial_preset.to_string());
    let managed = move || ManagedAiProvider::from_endpoint(&preset.get());
    let key = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let refresh = RwSignal::new(0);
    let is_edit = configured.is_some();
    let configured = StoredValue::new(configured);
    let same_endpoint = move || {
        configured.with_value(|p| {
            p.as_ref()
                .is_some_and(|p| provider_base(&p.endpoint) == provider_base(&endpoint.get()))
        })
    };
    let catalog = LocalResource::new(move || {
        refresh.track();
        let provider = configured.get_value();
        async move { Some(discover(&provider?).await) }
    });
    let catalog = Signal::derive(move || catalog.get().flatten());
    let fetch_error = move |err: api::ApiErr| error.set(Some(err.message()));
    let save_provider = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let current = configured.get_value();
        let (method, url) = current.map_or_else(
            || ("POST", PROVIDERS.to_string()),
            |p| ("PUT", format!("{PROVIDERS}/{}", api::enc(&p.id))),
        );
        let key = key.get_untracked().trim().to_string();
        let input = SaveReplyProvider {
            managed: managed(),
            name: name.get_untracked(),
            endpoint: endpoint.get_untracked(),
            model: model.get_untracked(),
            api_key: (!key.is_empty()).then_some(key),
        };
        spawn_local(async move {
            let result = api::send::<_, ReplyProvider>(method, &url, &input).await;
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(provider) => {
                    app.toast_ok("AI provider saved");
                    saved.run(provider);
                }
                Err(err) => fetch_error(err),
            }
        });
    };
    view! {
        <form class="ai-provider-form" on:submit=save_provider>
            <h4>{if is_edit { "Edit AI provider" } else { "Connect an AI provider" }}</h4>
            <label for="ai-preset">"Provider"</label>
            <select id="ai-preset" disabled=move || busy.get()
                prop:value=move || preset.get()
                on:change=move |ev| {
                    let value = event_target_value(&ev);
                    preset.set(value.clone());
                    if let Some((label, url)) = PRESETS.iter().find(|(_, url)| *url == value) {
                        name.set((*label).into());
                        endpoint.set((*url).into());
                    } else {
                        name.set(String::new());
                        endpoint.set(String::new());
                    }
                    model.set(String::new());
                    key.set(String::new());
                }>
                <option value="">"Custom endpoint"</option>
                {PRESETS.iter().map(|(name, url)| view! { <option value=*url>{*name}</option> }).collect_view()}
            </select>
            <Show when=move || managed().is_none()>
                <label for="ai-provider-name">"Name"</label>
                <input id="ai-provider-name" maxlength="120" autocomplete="off" placeholder="Optional"
                    prop:value=move || name.get() disabled=move || busy.get() on:input=move |ev| name.set(event_target_value(&ev)) />
                <label for="ai-endpoint">"API endpoint"</label>
                <input id="ai-endpoint" type="url" required maxlength="2048" autocomplete="off" spellcheck="false"
                    placeholder="https://provider.example/v1" prop:value=move || endpoint.get()
                    disabled=move || busy.get() on:input=move |ev| endpoint.set(event_target_value(&ev)) />
            </Show>
            <label for="ai-api-key">"API key"</label>
            <input id="ai-api-key" type="password" maxlength="4096" autocomplete="new-password"
                required=move || managed().is_some() && !(same_endpoint() && configured.with_value(|p| p.as_ref().is_some_and(|p| p.has_key)))
                placeholder=move || if same_endpoint() && configured.with_value(|p| p.as_ref().is_some_and(|p| p.has_key)) {
                    "Saved · enter to replace"
                } else if managed().is_some() { "Enter your provider API key" }
                else { "If required by your provider" }
                prop:value=move || key.get() disabled=move || busy.get() on:input=move |ev| key.set(event_target_value(&ev)) />
            <Show when=move || managed().is_none() || same_endpoint()>
            <Show when=same_endpoint fallback=move || view! {
                <label for="ai-default-model">"Default model ID (optional)"</label>
                <input id="ai-default-model" maxlength="200" autocomplete="off" spellcheck="false"
                    prop:value=move || model.get() disabled=move || busy.get() on:input=move |ev| model.set(event_target_value(&ev)) />
            }>
                <ModelPicker catalog refresh model=Signal::derive(move || model.get())
                    choose=Callback::new(move |value| model.set(value)) busy label="Default model (optional)" />
                <Show when=move || managed().is_none() && !model.get().is_empty()>
                    <button type="button" class="btn ghost sm" disabled=move || busy.get()
                        on:click=move |_| model.set(String::new())>"Clear default"</button>
                </Show>
            </Show>
            </Show>
            <div class="assistant-row">
                <button type="submit" class="btn primary sm" disabled=move || busy.get()>{move || if busy.get() { "Working…" } else if is_edit { "Save provider" } else { "Connect provider" }}</button>
                <button type="button" class="btn ghost sm" disabled=move || busy.get()
                    on:click=move |_| on_cancel.run(())>"Cancel"</button>
                {is_edit.then(|| view! {
                    <button type="button" class="btn ghost sm danger-text" disabled=move || busy.get()
                        on:click=move |_| {
                            let Some(provider) = configured.get_value() else { return };
                            busy.set(true);
                            error.set(None);
                            spawn_local(async move {
                                let result = api::delete::<wireshock_types::OkResponse>(&format!("{PROVIDERS}/{}", api::enc(&provider.id))).await;
                                if busy.try_set(false).is_some() { return; }
                                match result {
                                    Ok(_) => removed.run(()),
                                    Err(err) => fetch_error(err),
                                }
                            });
                        }>"Remove provider"</button>
                })}
            </div>
            {move || error.get().map(|value| view! { <p role="alert" class="assistant-error">{value}</p> })}
        </form>
    }
}
