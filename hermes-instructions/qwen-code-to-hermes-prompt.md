# Промпт: подключить Qwen Code к Hermes (модели Qwen по подписке Qwen Code)

Скопируй текст ниже и дай агенту (Qwen Code / Hermes), чтобы он воспроизвёл интеграцию.

---

Ты — инженер интеграции. Подключи агент **Hermes** (установлен в `/root/.hermes`, код в
`/root/.hermes/hermes-agent`, CLI `/root/.local/bin/hermes`) к подписке **Qwen Code**, чтобы в
Hermes в списке моделей (`/model`, Desktop/TUI) появились модели Qwen и работали через креды
Qwen Code. Qwen Code хранит креды подписки в `~/.qwen/subscription_credentials.json`
(поля `access_token`, `refresh_token`, `expiresAt`, `clientId`; OAuth-база `https://auth.qwen.ai`,
inference-база `https://api.qwen.ai/compatible-mode/v1`). Действуй по шагам, проверяй каждый.

## 1. Патч авторизации (hermes_cli/auth_qwen.py)
Hermes уже имеет провайдер `qwen-oauth`, но по умолчанию он читает порталный OAuth
(`~/.qwen/oauth_creds.json`, `portal.qwen.ai`). Пропатчь его под подписку Qwen Code (пометь
маркером `QWEN_SUBSCRIPTION_PATCH`, чтобы восстановить после `hermes update`):
- путь к кредам: если существует `~/.qwen/subscription_credentials.json` — использовать его;
- `resolve_qwen_runtime_credentials`: читать `access_token`/`refresh_token`/`expiresAt` из этого
  файла; при истечении (запас ~120 с) обновлять токен POST на `https://auth.qwen.ai/api/oauth/token`
  (grant_type=refresh_token, client_id из файла) под файловым локом
  `~/.qwen/subscription_credentials.hermes.lock` (чтобы не конфликтовать с самим Qwen Code);
  новые токены атомарно записывать обратно в тот же файл;
- `base_url` = `https://api.qwen.ai/compatible-mode/v1`.
Никогда не выводи значения токенов в лог/ответ.

## 2. Регистрация провайдера
Убедись, что `qwen-oauth` зарегистрирован в пуле кредов Hermes (`hermes auth list`); при
необходимости `hermes auth add qwen-oauth` (он подхватит файл подписки из шага 1).

## 3. Алиасы моделей (config.yaml профиля)
В `model_aliases` активного профиля (и профиля пользователя, напр. `artem`) добавь:
```yaml
  qwen4-max:    {model: "qwen4-max",    provider: qwen-oauth}
  qwen3.8-max:  {model: "qwen3.8-max",  provider: qwen-oauth}
  qwen3.8-flash:{model: "qwen3.8-flash",provider: qwen-oauth}
```
Точный список моделей получи живым запросом `GET {base_url}/models` с токеном подписки.

## 4. Патч каталога для пикера (hermes_cli/models.py)
Без этого строка провайдера в `/model` пустая. Добавь в `_PROVIDER_CATALOG_FETCHERS` fetcher
`"qwen-oauth": _qwen_oauth_catalog` (маркер `QWEN_SUBSCRIPTION_PATCH`): функция resolving креды
подписки → `fetch_api_models(api_key, base_url)`; при успехе возвращает живой список, иначе
`CuratedFallbackModels(["qwen4-max","qwen3.8-max","qwen3.8-flash"])` (короткий TTL fallback).

## 5. Кэш каталога по профилям (Desktop/TUI)
GUI-пикер (`model.options`) читает каталоги ТОЛЬКО из дискового кэша своего профиля
(`<HERMES_HOME>/provider_models_cache.json`). Для каждого нужного профиля заполни кэш:
```
HERMES_HOME=<дом профиля> <python hermes> -I -c "import sys; sys.path.insert(0,'/root/.hermes/hermes-agent');
import hermes_bootstrap; from hermes_cli.models import provider_model_ids;
print(provider_model_ids('qwen-oauth', force_refresh=True))"
```
Python-окружение hermes получи через `hermes --print-runtime-command` (обычно
`/root/.hermes/tools/python-*/bin/python3`; зависимости подключает `import hermes_bootstrap`).

## 6. Перезапуск и проверка
- Кодовые патчи (шаги 1, 4) требуют перезапуска gateway: `hermes gateway restart` (кратко
  отключит Telegram). Кэш/алиасы (шаги 3, 5) — без перезапуска.
- Проверь: `hermes -z "Reply with exactly: OK" -m qwen3.8-flash` и `-m qwen4-max` → ответ OK.
- Проверь пикер: `build_model_options_payload(load_picker_context())` для профиля должен вернуть
  строку `qwen-oauth` с 3 моделями.

## Подводные камни
- `hermes update` перезаписывает патчи — восстанавливай по маркеру `QWEN_SUBSCRIPTION_PATCH`.
- Не удаляй `.hermes.lock` и не подменяй общий файл кредов отдельным OAuth-входом.
- Профили изолированы: кэш каталога и алиасы нужны в КАЖДОМ профиле, где должны быть видны модели.
- Токены — секреты: не печатать, не коммитить; файл кредов общий с Qwen Code.
