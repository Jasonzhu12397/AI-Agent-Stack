# Built-in model providers

Doubao and Qwen are the workspace defaults. `model_api::bootstrap_platform_defaults`
runs after the schema migration on every API boot and is idempotent.

## Configuration

Set these variables in the API environment (`.env.cloud` or
`/etc/aiagent/ai-agent.env`) and restart the API:

```dotenv
MODEL_PROVIDER_ALLOWED_HOSTS=ark.cn-beijing.volces.com,dashscope.aliyuncs.com
PLATFORM_DOUBAO_KEY=<Volcengine Ark API key>
PLATFORM_QWEN_KEY=<DashScope API key>
```

The API stores only `env://PLATFORM_DOUBAO_KEY` and `env://PLATFORM_QWEN_KEY`
as credential references; the secret itself stays in the process environment.
Removing a key does not delete the provider row, but the model list marks it
not ready and the chat will not default to it.

## Selection rules

1. A member's linked personal account wins.
2. Otherwise the workspace pool is used: Doubao first, Qwen second.
3. Doubao's first preset model is linked to Qwen's first preset model as its
   fallback, so a Doubao quota or upstream failure can fall through to Qwen.
4. Tenant secret providers come next and the fake echo model last.

`GET /api/v1/tenants/{tenant_id}/projects/{project_id}/agent-chat/context/`
returns `default_model_id`, and the console selects it instead of the first row
in the list. Model rows expose `ready`, which is false when the referenced
environment key is missing, so an unconfigured workspace provider is never
selected as the default.
