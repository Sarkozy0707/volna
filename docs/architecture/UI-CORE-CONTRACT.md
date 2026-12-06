# Локальный контракт UI ↔ Rust

Проект контракта от 2026-12-05. Это новая граница следующего ядра, а не описание
всех уже существующих команд0.4. Текущий `contracts.rs` — полезная исходная точка;
существующий HTTP bridge пока обслуживает медиа, не весь чат.

## Владение состоянием

| Данные/действие | Единственный ответственный |
| --- | --- |
| Device identity, private keys, MLS state, membership/ACL | Rust services; renderer не получает секреты |
| Подлинность, порядок применения, редактирование/удаление | Conversation actor + verified event log |
| Локальное сохранение и отправка | Storage transaction + durable outbox worker |
| Непрочитанное, draft, поиск, выбранный канал | UI projection; локальные предпочтения через scoped storage port |
| Реальная доставка/число копий | Core, после соответствующих подтверждений |
| WebRTC capture/tracks/peer connections | Один media runtime с lease; Rust владеет membership/signaling policy |
| Файлы ОС | Native chooser/save adapter; renderer получает opaque handles |
| Тема Signal/Daylight | Локальное preference, сохраняется отдельно от сетевых событий |

## Команда, ответ, событие

Сначала handshake с версией протокола, nonce сессии окна и списком разрешённых
capabilities. Несовместимая major version — явная ошибка, а не молчаливый fallback.
ID — opaque строки, без имитации Discord snowflake или Matrix event IDs.

```json
{
  "version": 1,
  "request_id": "550e8400-e29b-41d4-a716-446655440000",
  "ui_session": "opaque-local-window-session",
  "command": {
    "type": "message.send",
    "conversation_id": "opaque-conversation-id",
    "channel_id": "opaque-channel-id",
    "client_message_id": "another-unique-id",
    "expected_epoch": 12,
    "text": "Привет"
  }
}
```

Request acceptance означает проверку/постановку в bounded queue, а не доставку.
`message.committed` публикуется только после успешной локальной storage transaction.
Повтор с тем же client_message_id и тем же body возвращает прежний результат;
повтор с другим body отклоняется. Уникальность проверяется в storage, не только RAM.

```json
{
  "version": 1,
  "revision": 108,
  "type": "message.committed",
  "request_id": "550e8400-e29b-41d4-a716-446655440000",
  "conversation_id": "opaque-conversation-id",
  "message_id": "content-bound-event-id",
  "state": "local_committed"
}
```

`replication.changed` отдельно сообщает подтверждённые storage leases и желаемое K.
`delivery.received` означает подтверждение разрешённого устройства получателя;
`delivery.read` — отдельная опциональная функция, не выводится из connected=true.
Lease/ACK от узла — утверждение аутентифицированного узла, не доказательство
физического диска и не гарантия против сговора реплик.

## Набор портов

| Порт | Команды | События / отказ |
| --- | --- | --- |
| Conversations | create, join, close-view, retry-connection | prepared, joining, syncing, active, degraded, rejected |
| Membership | propose-add/remove, approve, rotate, recover | epoch-changed, conflict, authority-unavailable; не «успех» при enqueue |
| Messages | send, edit, delete, react, page, search | committed, projection-changed, delivery/replication-changed |
| Invites | prepare, copy, inspect, accept | ready, expired, invalid, approval-needed; secret не попадает в telemetry |
| Files | choose, attach-handle, save-object | progress, rejected-size, unavailable, user-cancelled |
| Calls | open-room, join, leave, set-mute/deafen, explicit camera/screen | local/remote sessions, tracks, quality, reconnecting, lease-lost |
| Network | inspect, retry, set-automatic-policy | actual direct/relay/mixed/unknown, dependency status |
| Resources | inspect-budget, set-policy, opt-in-helper, pause | admitted/rejected, used/reserved, deficits, lease expiry |
| Appearance | set-theme(signal/daylight) | persisted local appearance-changed |

Renderer может скрыть действие по capabilities, но Rust повторно проверяет права
и текущую epoch при выполнении. Stale async result относится к исходному actor,
request и generation; закрытие/повторное вступление не переадресует его в новую сессию.

## Ошибки и восстановление UI

Ошибка содержит код, retryable, необязательный retry_after_ms и безопасный текст.
Минимальные коды: invalid_input, forbidden, stale_epoch, busy, offline,
resource_exhausted, invalid_invite, operation_cancelled, storage_failure,
protocol_mismatch, resync_required. Ни exception stack с секретами, ни SDP/keys.

Черновик очищается после подтверждённого commit, а не enqueue. При отказе, потере
IPC или переподключении текст остаётся. Join input сохраняется до подтверждения;
rejoin уже известного room выбирает именно его и не ждёт появления нового room ID.
Локальный unread не превращается в чужой read receipt. Наличие member в истории
не означает online. Открыть голосовую комнату можно первым и ждать собеседника.

Snapshot имеет revision; подписка продолжает события после неё. При overflow или
разрыве revision UI запрашивает snapshot/pages заново. Предлагаемые начальные caps:
256 events/1МиБ на окно; страницы истории — до100 элементов И512КиБ фактического
сериализованного объёма; message input — до16КиБ UTF-8. Это проектные значения,
нуждающиеся в проверке нагрузки, не результаты benchmark. Backpressure явен.

## Окна и разрешения

Chat window: разрешённые room projections/commands и вызов native chooser.
Media window: только конкретная call context, lease, devices и signaling;
нет истории, group keys или export identity. Settings: локальные предпочтения и
разрешённые policy commands, без произвольного shell, SQL или network proxy.
Не объединять широкие host capabilities с ограниченной media capability.

Bundle-only content, CSP, запрет произвольной remote navigation и auto-open ссылок.
Если используется loopback port, сохранить exact Host/Origin, memory bearer,
непредсказуемый порт, body/handler caps и отсутствие CORS. Tauri invoke также
получает command allowlist и window scope, а не универсальный execute(action).

File handle выдан только после явного выбора, имеет scope/срок и размер. UI не
передаёт путь к любому файлу ОС как доверенное основание для чтения. Save не
перезаписывает существующий файл молча. Приглашения и ключи не помещаются в query,
логи, analytics или remote image URLs. Компрометация собственного renderer остаётся
риском; capability границы не делают вредоносный UI безопасным автоматически.

## Гейт адаптера

Один реальный экран: create → ready invite → join → waiting/sync → send/edit/file →
reconnect → call → leave. Без запросов к upstream account/CDN/API. Проверить lost
response/retry, duplicate commands, stale results, backpressure, permission denial,
draft recovery и оба theme режима. Только после этого расширять число экранов.
