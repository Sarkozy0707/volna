# Volna: предложение распределённого ядра общения

Дата: 2026-12-05. Статус: **архитектурное предложение, не реализация и не независимый аудит**.

Основа подготовлена отдельным архитектором; координатор унифицировал K как общее число копий. Основной проект остаётся
на фактической базе 0.4. Сборки, тесты, чужой код, relay и сервисы не запускались;
зависимости, аккаунты, настройки ОС и основные исходники не менялись. Официальные
спецификации и публичные метаданные прочитаны как данные. Скиллы не применялись.

Обозначения: **[0.4]** — найдено в текущем коде; **[ПРОЕКТ]** — предлагаемое;
**[ПРОБЕЛ]** — необходимого механизма пока нет; **[ЦЕЛЬ]** — проверяемая гипотеза,
а не измеренный показатель. Числа новых квот ниже являются начальными настройками
для испытаний. Ни один новый протокол, MLS, SFU или backup provider из этого
документа не установлен и не подключён.

## 1. Рекомендуемое решение

Развивать самостоятельное Rust-ядро, которое владеет идентичностями, составом
групп, журналами, доставкой, репликацией и бюджетами. Discord-подобный интерфейс
потребляет его команды и проекции. Внешний вид не определяет сетевой протокол.

Для первого безопасного поколения новых разговоров предлагается:

1. Отдельная идентичность пользователя и отдельные ключи каждого устройства.
2. Actor на разговор/домен доступа, локальный durable outbox и идемпотентный inbox.
3. MLS через существующую библиотеку для групповых ключей. Кандидат для проверки —
   OpenMLS **0.9.2**, без собственной реализации MLS.
4. **Одна owner-authority с одним активным control writer на разговор** для
   последовательности изменений состава. Она не пересылает весь чат и не обязана
   быть онлайн для обычного обмена в последней известной эпохе. Когда она офлайн,
   изменения состава и некоторые обновления ключей ждут.
5. Три целевых зашифрованных копии всего: локальная и две удалённые, только если найдены реальные
   согласившиеся узлы с ресурсом. Отдельно показывать достигнутое число копий.
6. Прямые соединения, несколько независимо управляемых discovery/relay маршрутов
   и сохранённые контакты. N0 остаётся допустимым bootstrap для прототипа, но не
   считается несколькими независимыми операторами.
7. Сначала измеряемый AV mesh для малых комнат. SFU с SFrame — отдельный этап с
   собственным оператором, ресурсом, проверкой браузерного API и моделью доверия.

Не выбирать сейчас Raft-кластер или голосование для каждого сообщения. Не
объявлять «2 из 3» защитой от Byzantine-узлов. Не выбирать MLS-ветку по меньшему
хэшу и не сливать конфликтующие ratchet states как обычный CRDT. Обычная
координационная роль не должна приобретать право изменять ACL или ключи.

## 2. Что действительно имеется в 0.4

| Область | [0.4] Фактическое поведение | [ПРОБЕЛ] до предлагаемого ядра |
|---|---|---|
| Личность | Постоянный Ed25519 профиль; PeerId и Iroh EndpointId выведены из того же seed | Нет UserId, сертификатов устройств, отзыва устройства, безопасного multi-device |
| Секрет группы | Случайный общий 256-bit ключ, подписанный owner descriptor, ID привязан к ключу и владельцу | Нет эпох, MLS, ротации при исключении, FS/PCS для чата |
| Журнал | Подписанные события, content-bound ID, author-local sequence; SQLite хранит ciphertext | Нет durable outbox с состоянием доставки и per-recipient acknowledgements |
| Права | Создание каналов и административные действия owner-only; Moderator — отображаемая роль | Нет общего causal ACL, конкурентных admin changes и отзыва уже выданного секрета |
| Сходимость | Фазовая проекция Join → owner channels/roles → messages → edits/reactions → deletions | Это не полный CRDT, consensus или политика разрешения MLS forks |
| Репликация | GossipSub и зашифрованные страницы истории от доступных держателей ключа | Нет обещаний хранения на K узлах, leases, repair planner или слепых offline mailboxes |
| Доступность | Iroh 1.6/N0, LAN/mDNS, native TCP/QUIC/DCUtR, добровольный circuit relay | N0 — один оператор; полностью автономной независимой discovery-сети нет |
| AV | Браузерный WebRTC; voice/camera/screen; малый mesh; непрозрачный UDP carrier через P2P | Нет SFU, SFrame, передачи AV через отдельный unreliable native transport и доказанного масштаба больших комнат |
| Хранение | WAL, synchronous FULL, profile lock; лимит 20 000 событий/комнату, вложение 256 KiB | Секреты профиля лежат в локальной БД без DPAPI/пароля; нет продукта восстановления |
| UI/core | Command/ViewState уже отделяют некоторые действия от отображения | Engine остаётся одним крупным владельцем сети, store, проекции и звонков; UI привязан к конкретным формам снимка |

Сейчас история нового приглашённого участника доступна по общему ключу. Удаление
строки из проекции не стирает копии у других участников. Исключение из будущего
списка без смены ключей не отзывает доступ. Транспортный Noise/Iroh и DTLS/SRTP
не заменяют протокол ключей для сохранённого группового чата.

Сетевые ограничения 0.4 уже полезны, но не являются распределённым resource
manager: 32 Iroh carrier jobs/listeners, 256 KiB QUIC windows, 10 s handshake;
до четырёх контактов/16 KiB в приглашении; bounded history pages; до восьми AV
peers, 256 KiB UDP queue/peer, TTL 250 ms, batch 32 datagrams/48 KiB, четыре
tunnel requests in flight/peer и входной лимит 2 MiB/s/2048 packets/s.
Последний TTL относится к пользовательской очереди, не доказывает максимальный
возраст пакета в kernel/network. TCP/ordered streams могут добавлять задержку.

Документы 0.4 описывают локальные и внешние relay smoke с искусственными
источниками. Проверку между двумя реальными домашними сетями/CGNAT, физическими
устройствами, длительный стресс и production SLA они не заявляют. Здесь эти
проверки не повторялись.

## 3. Неизменные границы системы

- Нет обязательного центрального сервера аккаунтов, чатов, AV или общего журнала.
  Разговоры не зависят от одного владельца всей сети.
- «Нет одного обязательного сервера» не означает «никто никогда не запускает
  доступные извне узлы». Непроходимый NAT/CGNAT/firewall требует достижимого
  посредника или другого разрешённого маршрута. Если их нет, данные остаются локально.
- Discovery, transport relay, offline storage, membership authority и SFU —
  разные роли. Можно совместить их на одной машине, но это один failure domain.
- Конечное устройство расшифровывает данные. Malware/владелец скомпрометированной
  ОС, приглашённый участник и получатель скриншота могут сохранить plaintext.
- Revocation защищает последующие ключи и права, а не уничтожает старые знания.
- Надёжность условна наличием устройств, ключей, свободного диска и маршрутов.
  Нет обещаний «всегда онлайн», «0 loss», сетевого exactly-once или анонимности IP.
- Каждый helper добровольно принимает роль с явными CPU/disk/uplink/battery
  лимитами; обычный участник не становится публичным relay/SFU автоматически.

## 4. Разделение модулей и процессов

### 4.1 Предлагаемые границы Rust

| Модуль/контракт [ПРОЕКТ] | Владелец состояния и обязанности | Чего у него нет |
|---|---|---|
| `identity` | UserId, DeviceId, сертификаты, локальный vault, safety numbers | UI, автоматического доверия nickname/DNS |
| `conversation::Actor` | Один mutable writer на локальный разговор; команды, causal frontier, проекция | Глобального сервера всех разговоров |
| `membership` | Control chain, роли, состав устройств, authority policy, cut/fork state | Права расшифровывать весь чужой трафик по роли координатора |
| `crypto::MlsProvider` | Узкий adapter к выбранной версии OpenMLS, ключевые переходы и exporter | Собственной TreeKEM/HPKE/ratchet реализации |
| `journal/outbox/inbox` | Транзакции, дедупликация, намерения, ciphertext, pending acknowledgements | Обещаний сетевого exactly-once |
| `sync` | Summary, bounded ranges/hash requests, missing dependencies, anti-entropy | Авторизации по чужому времени или SQL rowid другого узла |
| `replica` | Offers, capability leases, K placement, receipts, repair | Бесплатного диска/вечного хранения без реальных поставщиков |
| `blob` | Шифрованные chunks, manifest, resumable transfer, retention | Автозапуска/автосохранения полученных файлов |
| `resource` | Общий device budget и приоритетная fair queue | Независимой безлимитной очереди каждого actor |
| `transport/discovery` | Direct/native/Iroh/circuit links, reachability, operator profiles | Решения о составе группы по факту сетевого подключения |
| `calls` | Call/session membership, track intent, media-key lifecycle, route/budget policy | Автоматического захвата устройств по сетевой команде |
| `api/projection` | Версионированные команды, результаты, UI/media projections без секретов | MLS private state, room keys, файлового доступа по удалённой строке |
| `desktop-ui`, `media-platform` | Навигация, темы, локальные unread, accessibility; устройства через явное действие | Собственной сетевой/ACL истины |

Conversation — домен доступа, не обязательно визуальная колонка Discord.
Первый MVP: одна MLS-группа на небольшое сообщество с одинаково доступными
публичными текстовыми каналами. Private channel/DM с другим составом — отдельная
conversation/MLS-группа и отдельный actor. Нельзя спрятать канал только в UI,
оставив общий ключ всем участникам. Позже community actor может координировать
подгруппы, но исключение участника должно охватывать все затронутые группы.

### 4.2 Локальное выполнение

Actors — задачи/состояния, а не отдельный OS thread на каждый канал. Активные
actors ограничены; неактивные выгружают проекцию и загружаются по необходимости.
Сетевой reactor, media control и SQL worker не должны блокировать друг друга.
Для SQLite — один bounded writer queue и короткие транзакции; тяжёлые hash/crypto
операции — ограниченный worker pool. Timeout UI не отменяет посередине переход
криптографического состояния: операция завершается commit/rollback и результат
доступен по command_id. Отдельный actor не обходит общий бюджет устройства.

Переход выполняется: `validate → authorize → durable transaction → publish result`.
Ни захват камеры, ни отправка в сеть не являются побочным эффектом рендера UI.

## 5. Контракт ядра и любого интерфейса

[ПРОЕКТ] `CoreCommand { command_id, conversation_id, kind }` и
`CommandResult { command_id, accepted_local | rejected, reason, local_revision }`.
Повтор того же command_id с тем же payload возвращает прежний результат;
другой payload с тем же ID отвергается. Команды: Send/Edit/Delete, RetryDelivery,
ProposeMembershipChange, AcceptInvite, JoinCall/LeaveCall, TrackIntent, ExportBackup.

`CoreEvent` разделяет CommandResult, MessageDeliveryChanged, MembershipChanged,
ReplicaHealthChanged, CallStateChanged и локальные Snapshot/Delta. Delta имеет
локальный revision; при разрыве последовательности UI запрашивает snapshot.
Медленный UI получает последнюю проекцию, а не безграничную историю уведомлений.

В результате UI отдельно показывает:

- доступность сети и фактический direct/relay/mixed/unknown путь;
- синхронизацию истории конкретного разговора;
- сохранение и доставку конкретного сообщения;
- достигнутое число резервных копий;
- состояние состава/эпохи и причину ожидания;
- состояние устройств и качества звонка.

`Connected` не равен `HistoryReady`, `ReplicaStored` не равен `Delivered`,
`Delivered` не равен `Read`. Локальные unread не отправляют read receipts.
Черновик очищается по подтверждённому локальному commit своей команды;
ошибка другого действия его не снимает. Rejoin известной комнаты обновляет
контакты и выбирает её по ожидаемому ID, а не ждёт появления нового ID.

Темы Signal/Daylight, выбранный канал и compose draft — локальные presentation
preferences. Они не входят в membership/MLS события. Медиапанель получает только
разрешённую проекцию; существующие loopback token/Host/Origin/lease границы
сохраняются. Допустимо заменить UI позднее без переноса ключевой логики в JS.

## 6. User identity, device identity и доверие

[ПРОЕКТ] UserId — отпечаток публичного root identity key. Это криптографический
псевдоним, не доказательство имени человека. DeviceId имеет собственный ключ.
User root подписывает ограниченный DeviceCertificate с DeviceId, MLS signing key,
Noise key, Iroh key, serial/generation, сроком и назначением. Ключи разных
назначений не обязаны быть одним seed: в новом протоколе их связывает сертификат.
0.4 сохраняет прежнее соответствие в legacy adapter, без тихой замены PeerId.

Цепочка делегации ограничена двумя уровнями; произвольные сертификатные графы не
принимаются. Важные контакты подтверждаются QR/safety number вне ненадёжного
discovery. DNS даёт адрес, не authority ключей. Первый контакт — явный trust-on-first-use
или проверенное приглашение; смена root key требует предупреждения.

Начальная цель: до четырёх устройств/пользователя. Новое устройство создаёт новые
ключи и KeyPackage; уже доверенное устройство/root разрешает привязку. Оно не
клонирует живой MLS ratchet и device sequence старого ноутбука. В группы оно
входит отдельным leaf согласно политике. Если для Add нужен owner writer и он
офлайн, пользователь видит ожидание, а не получает общий ключ обходным путём.

Компрометация device key → отзыв его credential и Remove в затронутых группах.
Компрометация owner control key → инцидент authority, а не обычная смена маршрута.
Компрометация root/recovery trust anchor не исправляется числом реплик: нужен
явный переход доверия/новый разговор с проверкой участников.

### 6.1 Стабильная идентичность разговора [ПРОЕКТ]

ConversationId — domain-separated hash канонического GenesisRecord: версия,
случайный 256-bit nonce, creator root public identity и начальная policy. Подпись
создателя проверяется отдельно. Group secret и текущая MLS epoch в идентификатор
не входят: ротация ключей не меняет разговор. Exact encoding/domain и test vectors
зафиксировать до wire implementation. Genesis и control chain связывают новый
протокол; legacy0.4 ID/подписи не переписываются ради совпадения.

## 7. MLS: стандартная криптография, прикладная политика отдельно

RFC 9420 описывает групповое согласование ключей с FS/PCS и линейными эпохами;
раздел 14 требует от приложения способа разрешать конкурирующие Commit.
Это не спецификация ACL, доставки, хранения или выбора лидера. В Volna надо
самостоятельно определить эти прикладные правила, не менять алгоритмы MLS.
[RFC 9420](https://www.rfc-editor.org/rfc/rfc9420.html#section-14).

Кандидат для отдельного dependency/compatibility spike — OpenMLS **0.9.2**:
официальные crates.io metadata указывают MSRV **1.91.0**, checksum
`ce4173f914cbc2dd28d9499f19e92f3e1bfebd9eea1607889924a77ca63d3ffc`.
Версия **0.10.0-rc.1** требует **1.94.0** и не подходит текущему Rust 1.92 без
отдельного решения. Это рекомендация для проверки, не допуск зависимости и не
обещание совместимости всего графа. Текущая online book может описывать более
новую API: сверять с конкретной crate, provider и lock. Windows target проекта
проверять отдельно; CI target библиотеки не равен проверке нашего executable.
[crate 0.9.2](https://crates.io/crates/openmls/0.9.2),
[официальная книга](https://book.openmls.tech/).

Спайк обязан проверить: Group create/Add/Remove/Update, pending commit/merge,
устойчивое хранение provider, duplicate/reordered input, большие пропуски,
атомарность с outbox, сохранение/загрузку и аварийные точки. Выбирать поддержанный
standard ciphersuite и один provider; не включать content-debug/crypto-debug.
Ни API с названием fork-resolution, ни успешная криптографическая верификация
не заменяют прикладную канонизацию control chain.

Forward secrecy не означает, что сохранённая история исчезнет при утечке
архивного ключа. PCS требует соответствующего честного key update и удаления
старых секретов; при скомпрометированном endpoint или постоянно атакующем insider
это не обещание «самовосстановления». Задержка owner writer задерживает commit
updates — явная цена выбранного простого MVP.

## 8. Состав и эпохи: выбранная authority модель

### 8.1 Канонический control stream [ПРОЕКТ]

На разговор есть один owner trust anchor и один активный control writer key.
ControlRecord связывает version, conversation_id, writer_generation,
control_sequence, parent_control_hash, MLS parent epoch/group context,
hash принятого MLS Commit, изменение ACL и подпись authority. Новое состояние
получают от любого peer, но авторизует его подпись owner writer. Одно устройство
writer пишет этот журнал транзакционно. Chat data не проходит через него.

Сначала writer сохраняет предложение, проверяет policy и выбранный MLS Commit,
затем атомарно фиксирует единственного преемника control head и собственное
состояние. Welcome/new-epoch visibility публикуются после принятия перехода.
Получатель проверяет непрерывность control chain и policy перед merge staged
commit. Сам факт валидной MLS подписи любого участника не разрешает Add/Remove.

В MVP offline owner означает: нельзя принять новый состав/role grant/контрольный
переход. Остальные участники продолжают обычный чат в последней известной эпохе,
если их локальная policy это позволяет. Commit proposals можно накапливать
bounded очередью. Нельзя выдавать «изменение принято», пока authority не подтвердит.

Два разных подписанных преемника одного control head — equivocation или ошибка
восстановления writer. Состояние `MembershipConflict`: не выбирать меньший hash,
не продолжать новые group writes на случайной ветке. Сохранить доказательство,
остановить контрольные переходы и выполнить явное восстановление через заранее
проверенный offline recovery anchor либо создать новую группу. Если anchor
скомпрометирован, автоматического безопасного выбора победителя нет.

Перенос writer требует отдельного подписанного handoff с остановкой старого
writer и подтверждённым control head. Само поле generation не является сетевым
замком и не доказывает, что старая копия выключена. При неопределённом head или
двух действующих копиях применяется conflict/recovery policy. Автоматический
безопасный failover control authority в MVP не заявляется.

### 8.2 Почему не Raft/BFT сейчас

Три фиксированных controller с Raft и большинством 2 могут быть следующим
вариантом **только crash-fault** координации. Это не защита от злонамеренного
controller и не решает само по себе криптографическое доверие владельцу. Такой
вариант добавляет election, joint reconfiguration, log repair и operational cost.
В MVP он не выбран. Byzantine admin consensus потребует отдельного протокола,
модели отказов и независимой проверки; строка «quorum 2/3» не является решением.

Выбор временного scheduler для размещения реплик/выбора media relay допускается
по deterministic rendezvous + lease. Он всего лишь предлагает работу. Любой
peer проверяет capability, epoch и свой budget; потеря scheduler не отменяет
ACL, не выдаёт ключи и не останавливает уже подтверждённую доставку.

## 9. Partition, revoke и причинность ACL

Нельзя одновременно гарантировать доступность записей в любой изолированной
части сети и немедленный глобальный отзыв доступа. Устройство, не узнавшее о
revoke, может продолжить шифровать в старую эпоху. Исключённый участник знает её
ключи. Ни remote timestamp, ни «сейчас позднее» это не исправляют.

Предлагаемые правила:

1. Известна новая принятая эпоха → новые writes со старой epoch fail closed.
   Outbox остаётся локально и после sync повторно авторизуется; для разрешённого
   автора payload шифруется заново в текущей эпохе с сохранением logical operation ID.
2. Не хватает control/dependency records → `WaitingForMembership`/`MissingParents`,
   без отправки по заведомо устаревшей известной policy.
3. Полностью изолированный peer, не знающий о новой эпохе, может локально принять
   pending сообщение. Подтверждение в его partition не доказывает актуальность
   состава во всей сети. Это отражается в статусе и ограничении конфиденциальности.
4. Удалённый клиент не получает новые epoch secrets. Уже полученное, ciphertext
   прошлых эпох и plaintext копии не отзываются.

Для перехода E → E+1 authority фиксирует закрываемый frontier старого журнала:
проверенные device heads/prefixes. Старые события, включённые в этот cut, остаются
историей. Поздние old-epoch события за cut не становятся новыми writes только
из-за старой даты; они quarantined. Честный всё ещё допущенный автор может
перепредъявить их в новой epoch. Участник, которого уже отозвали, не получает
этого права. Непопавшее в cut честное offline сообщение может ждать решения:
система сохраняет его локально, но не обещает безусловное принятие.

Это прикладная политика Volna, требующая прототипа и review, не функция OpenMLS.
Строгий режим «не публиковать без свежего подтверждения authority» возможен,
но потеряет доступность при её отключении и не является выбранным обычным режимом.
MLS architecture отдельно обсуждает delivery consistency, ACL и multi-device;
стандарт не требует единственного общего сервера доставки.
[RFC 9750](https://www.rfc-editor.org/rfc/rfc9750.html#section-5).

## 10. Causal event log и merge

[ПРОЕКТ] ApplicationEvent содержит conversation_id, logical_op_id, device_id,
local author_seq, prev_author_hash, до 16 causal parent hashes, control_head,
тип и payload. Подпись устройства связывает эти поля; событие передаётся внутри
MLS application ciphertext. Отдельная подпись позволяет проверять авторство при
разрешённом экспорте старой истории без передачи old MLS ratchet. Это осознанная
атрибуция к устройству; deniability для такого архива не заявляется.

EnvelopeId — hash канонического versioned envelope/ciphertext, LogicalOpId —
стабильный идентификатор пользовательского действия. Они не взаимозаменяемы:
перешифровка меняет envelope, но не превращает повтор той же операции во второе
сообщение. Одинаковый LogicalOpId с несовпадающим payload digest отвергается как
конфликт. Plaintext hashes не публикуются в discovery/слепом storage каталоге.

Локальная транзакция выделяет author_seq. Входящий sequence не меняет локальный
генератор. Огромный sequence не вызывает цикл от последнего номера до него:
запрашиваются bounded hash/range dependencies. Пределы parents, missing queue,
глубины обработки за tick и байтов обязательны до выделения больших буферов.

Merge data-log — union уже проверенных EventId с deterministic causal projection.
Права проверяются по указанному принятому control head и зависимостям, не по
текущему nickname и не по времени чужих часов. Edit ссылается на original message;
concurrent edits сохраняются как revisions с детерминированным отображением
конфликта. Delete — авторизованный tombstone, reaction — add/remove operation ID,
а не toggle, который повторная доставка может применить повторно.

Порядок показа: причинный порядок; параллельные события получают стабильную
техническую tie-break позицию. Пользовательское время показывается как метаданные.
Такой tie-break допустим для отображения сообщений, **не для выбора MLS epoch**.
Equivocation одного DeviceId/author_seq фиксируется и останавливает его дальнейшие
неоднозначные writes; один живой профиль нельзя копировать как два writer устройства.

## 11. Durable outbox, inbox и реальные acknowledgements

### 11.1 Транзакционная граница

`Intent → Authorized → SealedAndCommittedLocal → Sending → acknowledgements`.
В одной устойчивой операции должны согласоваться device sequence, изменённый
MLS provider state, ciphertext outbox и логический event. Опасен вариант,
где ciphertext отправлен, а ratchet state откатился после crash. Спайк должен
доказать общую transaction boundary provider+SQLite либо выбрать другой
проверяемый storage adapter; набор независимых save() этого не доказывает.

После локального commit повтор отправляет **те же байты**, а не повторно шифрует
ту же версию сообщения новым переходом ratchet. После известной смены epoch
нужна новая авторизация и новая sealed версия. Отмена/timeout UI не оставляет
половину криптографического перехода. Повторный запуск сканирует durable outbox.

Inbox имеет unique envelope/logical-operation ограничения и commit до ACK.
At-least-once retransmission вместе с идемпотентным эффектом дают один локальный
результат при согласованном store. Это не гарантия чистого exactly-once сети,
особенно после потери БД, истории дедупликации или ручного восстановления.
SQLite FULL/WAL полезны, но аппаратная честность flush и правильная граница
транзакции остаются условиями.
[SQLite WAL](https://sqlite.org/wal.html), [atomic commit](https://sqlite.org/atomiccommit.html).

### 11.2 Значение статусов

| Состояние [ПРОЕКТ] | Что доказано | Чего не доказано |
|---|---|---|
| SavedLocal | Устойчивая локальная запись принята | Кто-либо получил её по сети |
| ReplicaStored(node, expiry, hash) | Конкретный узел подписал принятие ciphertext до срока | Он не лжёт, останется онлайн или даст байты завтра |
| Delivered(device) | Допущенное устройство подтвердило inbox commit/decrypt по policy | Человек открыл сообщение |
| Applied(device) | Устройство применило событие к проекции | Прочтение человеком |
| Read(user/device), opt-in | Получен отдельный пользовательский сигнал | Объективное внимание человека |
| NoReplica/WaitingForPeer | Доставка пока не подтверждена | Потеря локально сохранённого сообщения |

Receipts подписаны, связаны с digest/epoch/device и защищены для разрешённого
получателя. Read receipts выключены по умолчанию; не надо раскрывать их всем
участникам общим broadcast. Lost ACK вызывает повтор, а не новый LogicalOpId.
Отправка, чтение, резервирование и доступность отображаются разными признаками.

## 12. Синхронизация и хранение истории

[ПРОЕКТ] `/volna/sync/2`: обмен принятой control head, bounded device frontiers и
Merkle/hash summaries; затем GetEventsByHash/GetBoundedRanges и chunked ответы.
Чужой SQLite cursor не является глобальной позицией. Ограничения на запрос,
заявленный размер, expansion при декодировании и итоговую память независимы.
Control/dependencies обслуживаются раньше фонового полного архива.

Длинный offline gap не означает бесконечное хранение past epoch keys. Начальная
цель: ограниченное окно catch-up, например семь суток/64 прошедших epochs —
**параметры для испытаний**, не гарантированная возможность decrypt любого gap.
Просрочившее окно устройство делает контролируемый rejoin; история доставляется
отдельным разрешённым archive export, не обходом membership.

Слепые копии MLS envelopes полезны для доступности сообщения, но не восстанавливают
утраченные ключи. Для долговременной истории предлагаются два разных класса:

- **EnvelopeCatchup**: ciphertext/commits для ещё способного догнать участника.
- **PersonalArchive**: зашифрованный для конкретного пользователя архив уже
  прочитанной им истории и вложений, с подписью manifest и политикой retention.

Второй класс сознательно сохраняет историю. Компрометация archive decryption key
раскрывает этот архив; нельзя одновременно хранить расшифровываемый backup и
обещать FS против утечки всех ключей backup. Старые live MLS secrets не нужно
хранить вечно ради поиска по чату. Новому участнику старую историю выдаёт уже
допущенный exporter согласно явному history_scope, а не произвольный storage node.

## 13. Offline encrypted replicas: K означает настоящие копии

[ПРОЕКТ] Target **K_total=3 устройства: одно локальное и два удалённых**. Для удалённых
копий желательны два отдельно настроенных operator/failure domains. Eligible suppliers:
другие согласившиеся участники, второй домашний desktop пользователя, community NAS,
добровольный storage helper. Нет фоновой покупки VPS и несуществующего хостинга.

Supplier отправляет подписанный offer: NodeId/operator profile, byte quota,
поддерживаемые классы, egress budget, max object size, lease expiry. Клиент не
считает self-declared operator ID доказательством независимости: доверенные
operator profiles/домены задаются явно. Три ключа на одной машине — не K=3.

StoreCapability связывает opaque namespace, permitted class, limits, срок и
issuer. Слепому helper не нужны room key/MLS state/история plaintext. Это не
бесконтрольный публичный object store. Получение по capability имеет отдельные
лимиты, чтобы объект нельзя было использовать для egress amplification.
Routing/namespace metadata и размеры полностью не скрываются.

Объект проходит PutOffer → admission/quota check → bounded chunks → durable commit
→ signed StoredAck(hash, bytes, expiry). Частичная запись не подтверждается как
полная. Планировщик хранит leases, проверяет выборочные retrievals, чинит дефицит
копий до удаления старых. Проверка владения байтами не доказывает будущую доступность.

Начальные цели: lease 24 h, renewal каждые 6 h; EnvelopeCatchup retention 7 days;
archive retention задаёт пользователь. Это отказы от обещания вечного хранения.
Если нет двух удалённых suppliers, UI показывает отдельно total copies и remote
ACK: например total 1/3, remote 0/2, и оставляет durable outbox. Повышенный профиль
K_total=4 с тремя удалёнными копиями — отдельная настройка, не default.
Если все держатели/маршруты недоступны, сообщение не может материализоваться у
получателя из discovery. Repair выполняется только при наличии хотя бы одной
доступной исходной копии и разрешённого бюджета.

Пример нагрузки, **расчёт, не измерение**: 10 000 сообщений/сутки по 1 KiB —
около 9.77 MiB логического тела. Две удалённые копии требуют около 19.5 MiB
суммарной передачи по replication edges/сутки без overhead и вложений. Семь суток —
около 68.4 MiB на каждого из двух suppliers. Файл 100 MB и две новые полные удалённые
копии требуют минимум 200 MB суммарной передачи по replication edges. Автор отдаёт
200 MB при прямой загрузке каждому либо 100 MB первому supplier, если тот за свой
egress передаёт вторую копию. Relay и retries добавляют трафик. P2P не отменяет расход.

Вероятность `1-(1-p)^K` применима лишь к условной модели независимых копий с
заданным p. Общий ISP, питание, N0, account root или домен управления коррелируют
отказы. Эта формула не является SLA Volna и не используется как зелёная гарантия UI.

## 14. Независимые discovery и relay

**[0.4]** N0 public relays: development/hobby, rate-limited, без SLA, официально
поддерживается latest stable. Внешний оператор видит адреса, EndpointId, время и
объём. Публичная сеть разрешена пользователем, но несколько регионов N0 — всё ещё
один оператор. [Официальная политика](https://docs.iroh.computer/iroh-services/relays/public),
[ограничения](https://docs.iroh.computer/relays/rate-limiting).

**[ПРОЕКТ]** ReachabilityProvider объединяет: LAN, свежие подтверждённые peer
contacts, private community contact exchange, независимые signed lookup providers
и не менее двух independently managed relay profiles для автономного развёртывания.
Iroh допускает custom relay/lookup конфигурацию; наличие API не означает, что
независимые операторы уже существуют в нашем продукте.
[Iroh builder](https://docs.rs/iroh/1.6.0/iroh/endpoint/struct.Builder.html).

ReachabilityRecord: device transport IDs, certificate binding, bounded addresses,
generation, expiry и подпись устройства. В публичной записи нет conversation IDs,
состава комнат, ключей, access capabilities, приглашений и истории. Private
контакты распространяются внутри защищённого разговора. Полностью закрытый lookup
и сокрытие сетевых метаданных — отдельная privacy задача, не обещание этой схемы.

Маршруты пробуются с backoff/rotation: direct reachable IPv6/IPv4, hole punching,
cached/peer discovery, operator relay A, operator relay B. Пиры подтверждают
криптографическую identity независимо от URL. При отказе N0 уже известные direct
связи и LAN продолжаются; холодный запуск двух NAT peers без работающего bootstrap
или relay может остаться в WaitingForRoute. Старое приглашение не гарантирует,
что его адреса ещё живы. Root identity/контакты не подменяются молча.

Кто обеспечивает публичный адрес, DNS/TLS, обновления, мониторинг и оплату канала
двух operator nodes — конкретное операционное решение сообщества. Приложение
может скрыть ручной ввод у конечного пользователя, но не создать эту инфраструктуру
самим названием «распределённая сеть».

## 15. Бюджеты ресурса и backpressure

### 15.1 Начальные гипотезы для desktop participant

| Ресурс [ЦЕЛЬ] | Стартовый предел/поведение | Проверка |
|---|---|---|
| Активные conversations | 32 actors; холодные состояния на диске | Открытие 33-й не создаёт ещё один безлимитный actor |
| Размер MLS-группы | 32 users / до 96 admitted devices; до 4 devices/user | Actual commit/catch-up cost на выбранном provider |
| Очередь actor | 256 commands и 8 MiB data, что достигнуто раньше | QueueFull возвращается до приёма бесконечного payload |
| Connections | 24 desktop / 4 mobile как начальный budget; отдельные handshake caps | Суммарный лимит, а не по 24 на каждый разговор |
| CPU фон | Два crypto workers; ограниченный batch с yield; целевой фоновый расход ≤10% одного logical core | Измерить на слабом CPU; это не уже действующий CPU limiter |
| RAM ядра | Soft target 256 MiB, hard data budgets 512 MiB; пересмотр по профилированию | Считать также очереди, decoder expansion, projection/cache; AV browser отдельно |
| Локальный data disk | Default 1 GiB + резерв места; retention/eviction до заполнения | DiskFull не превращается в false SavedLocal/StoredAck |
| Helper storage | Роль off по умолчанию; пример opt-in 2 GiB total / 128 MiB per namespace | Hard accounting и reclaim при истечении lease |
| Background uplink | Например 128 KiB/s и 512 MiB/day; настраиваемо | Считать actual wire bytes с relay/crypto overhead |
| Helper uplink | Явный cap; пример 5 Mbit/s, не обещание AV для большой комнаты | Измерить egress/ingress и dropped/deferred workload |
| Battery | Helper/SFU off на battery; background pause при low battery | Отказ роли сопровождается transfer/lease expiry, а не скрытой потерей данных |

Видео-декодеры, браузерный WebRTC и GPU memory не помещаются автоматически в RAM
бюджет Rust. Их учитывать в общей статистике устройства и в AV admission.
Числа должны корректироваться измерениями и настройками, не маркетинговой оценкой.

### 15.2 Планировщик

Высший класс — ограниченные control/epoch/revoke/dependency messages. Далее audio,
интерактивный текст и delivery acknowledgements; затем выбранное screen/video;
низший — history repair, attachment transfer и backups. Внутри классов — fair
queues по разговору и capability. У control тоже есть hard bytes/rate caps: иначе
любой пакет можно назвать control и вытеснить всё остальное.

Overload policy: audio/video теряют устаревшие пакеты/слои; history/blob ставятся
на паузу с resume offset; новые локальные сообщения сохраняются при наличии диска,
но не получают ложный remote ACK. До исчерпания журнала интерфейс показывает
QueueFull/StorageLow и даёт отменить/освободить место. Память не растёт вместе с
недоступностью собеседника. Каждые несколько секунд — единый device-wide refill;
ресурс, потраченный через relay, учитывается у обоих владельцев канала.

### 15.3 Abuse и Sybil

PeerId — ключ, не человек и не ограниченный ресурс. Нельзя обещать Sybil resistance
по одному счётчику «на PeerId». Нужны admission capabilities от доверенного
namespace, limits per issuer/group/IP/connection плюс global device ceilings.
IP rate limits могут задеть пользователей за общим NAT, поэтому не являются
единственной авторизацией. Reputation только подсказка; не переносить доверие
из публичного DHT в membership. Подписи/AEAD проверяются bounded workers после
дешёвых size/version/admission checks. Ресурс одного участника можно исчерпать
только в пределах его grant, но общий лимит действует даже при создании тысяч ключей.

## 16. AV: mesh, opaque relay и SFU — разная цена

### 16.1 Расчёт uplink

Пусть wire-equivalent audio A=0.064 Mbit/s, одна camera V=1.5 Mbit/s; это
**предположение бюджета**, не гарантированный битрейт/качество кодека.
B=A+V=1.564 Mbit/s. В полном all-to-all mesh uplink каждого `(N-1)B`, downlink
такой же, а суммарно отправляется `N(N-1)B`.

| Участников | Mesh uplink/participant при одной camera | Audio-only uplink/participant |
|---:|---:|---:|
| 2 | 1.564 Mbit/s | 0.064 Mbit/s |
| 4 | 4.692 Mbit/s | 0.192 Mbit/s |
| 8 | 10.948 Mbit/s | 0.448 Mbit/s |
| 16 | 23.460 Mbit/s | 0.960 Mbit/s |

Если одновременно camera 1.5 + screen 2.5 + audio 0.064, при N=8 uplink одного
участника становится **28.448 Mbit/s** до дополнительного carrier overhead.
Один opaque relay, пересылающий все копии mesh, не превращает семь публикаций в
одну: при N=8/B=1.564 у него около **87.584 Mbit/s ingress и столько же egress**.
Это около **39.4 GB egress в час** в десятичных единицах, до overhead. Для
добровольного узла с cap 5 Mbit/s такой сценарий физически не помещается.

### 16.2 Когда нужен SFU [ПРОЕКТ]

При одном encode/publication SFU снижает uplink клиента до B; для восьми
клиентов ingress SFU около 12.512 Mbit/s. Если каждый смотрит всех, egress SFU
остаётся около 87.584 Mbit/s. Simulcast повышает uplink на сумму слоёв;
active-speaker/layout subscriptions уменьшают egress, но это изменение продукта,
а не бесплатная оптимизация. Сначала admission по ресурсу, затем разрешение
включить дополнительный video/screen track. При дефиците — audio, lower layer,
меньше видимых камер или понятный отказ, а не тайное включение сильного чужого узла.

SFU может быть добровольной ролью community node/устройства, но нужен реально
достижимый канал и отдельный операторский budget. Это media forwarder, не обязательный
владелец сообщества. Конкретный поддерживаемый SFU implementation/library ещё
требует исследования; написание собственного SFU/криптопротокола не является
автоматическим следующим шагом.

### 16.3 E2EE и смена media forwarder

Для SFU недостаточно обычного hop-by-hop DTLS/SRTP до сервера: предлагается
SFrame поверх него, ключи только у конечных участников. RFC 9605 оставляет key
provisioning приложению, не скрывает весь metadata и не обеспечивает независимую
per-sender authentication против другого получателя с симметрическим ключом.
Не обещать больше этой модели. Уникальность sender/key/counter обязательна.
[RFC 9605](https://www.rfc-editor.org/rfc/rfc9605.html#section-7).

RFC **10079** (ноябрь 2026) обновляет registry SFrame cipher suites и добавляет
AES-256-CTR/HMAC-SHA512 constructions; это дополнение учесть при выборе библиотеки
и test vectors, а не писать собственный вариант шифрования.
[RFC 10079](https://www.rfc-editor.org/rfc/rfc10079.html).

[ПРОЕКТ] Media key context связывает conversation, принятый membership epoch,
call_id, sender device, track и новую track generation; ключи получает adapter
стандартного MLS exporter/SFrame provider. Перезапуск sender даёт новую generation,
а не повторяет counter с тем же base key. Remove/revoke вызывает новый media key
context и остановку использования известного старого. Задержанные кадры
ограничены jitter/TTL, не пишутся в outbox и не реплицируются как история чата.

Relay/SFU lease выбирается по достижимости и бюджету. Резервный forwarder не
получает media plaintext/MLS secrets; endpoint повторно устанавливает transport,
передаёт subscriptions и отправляет нужный keyframe. Допустим краткий overlap
с bounded duplicate suppression. Гарантии бесшовного zero-gap failover нет.

Первый AV milestone сохраняет малый mesh. Native unreliable datagram path —
направление для снижения head-of-line, не свойство уже реализованного ordered
carrier 0.4. SFrame в браузере зависит от конкретного Encoded Transform API и
проверенного Edge/WebView/runtime: W3C draft не доказывает поддержку платформы.
[WebRTC Encoded Transform, work in progress](https://w3c.github.io/webrtc-encoded-transform/).

## 17. Recovery, backup и несколько устройств

[ПРОЕКТ] Recovery имеет три независимые цели: восстановить user trust anchor,
прочитать свой архив и ввести новое устройство в текущие группы. Успех одной
не означает успех двух остальных.

- Локальный vault защищает device secrets средствами ОС/пользовательской защиты;
  это не защита от уже действующего malware в пользовательской сессии.
- Offline recovery secret создаётся криптографическим RNG и хранится пользователем
  вне постоянно включённого устройства. Его нельзя восстановить из nickname,
  публичного NodeId или числа storage replicas.
- PersonalArchive шифруется для отдельного backup recipient. Кандидат формата —
  поддерживаемый age v1 через проверенную Rust library, а не новый самодельный
  archive cipher. Выбор crate/version/provider и audit остаётся отдельным gate.
  [Формат age](https://age-encryption.org/v1).
- Восстановление сначала read-only проверяет signatures, hashes, version и
  completeness архива. Затем создаётся **новый DeviceId**, регистрируется у
  authority и выполняется MLS join/rejoin. Слепое продолжение старого live ratchet
  из откатившейся копии запрещено из-за риска повторного использования ключей/счётчиков.
- Потерянное старое устройство отзывается, а current epochs обновляются. Без
  доступной authority это pending действие; восстановленное устройство не получает
  автоматического права читать ещё не выданную ему новую epoch.
- Потеря всех decryption/recovery secrets — необратимая потеря доступа к ciphertext.
  Helper хранит байты, не мастер-ключ пользователя.

Retention/deletion охватывают локальный store, личный archive и supplier leases.
Tombstone обозначает логическое удаление; форензическое стирание со всех чужих
устройств не обещается. Важные checkpoint/backup manifests получают отдельные
версии и явный экспорт; их не надо путать с opaque transport state.

## 18. Threat/failure matrix

| Сбой/противник | Что уже помогает [0.4] | Ответ предлагаемого ядра | Остаток/честный предел |
|---|---|---|---|
| Owner приложение выключено | Участники могут обменяться уже известной историей | Data plane независим, control changes ждут writer | Новых membership решений нет до authority/recovery |
| N0 целиком недоступен | LAN/native/manual routes | Несколько операторов, cached/private contacts, backoff | Cold start двух непроходимых NAT peers может ждать |
| Единственный автор выключился до доставки | Только его локальная запись | Durable outbox + достигнутые K leases | local-only/remote 0/2 не превращаются в доставку |
| Supplier лжёт о хранении/удаляет объект | Специального механизма нет | Signed receipts, retrieval checks, repair по другим копиям | Будущую доступность/честность не доказать receipt |
| Partition во время revoke | Статический group key не отзывается | Epoch/control chain, known-revoke fail closed, quarantine старых writes | Неизвестный revoke не защищает уже использованную старую epoch |
| Поддельные wall clocks/huge sequence | Чужой clock не увеличивает local sequence | Hash dependencies, bounded frontiers, causal ACL | UI показывает sender time как недоверенные данные |
| Duplicate/reordered messages/ACK loss | Content IDs, history retry | Durable logical IDs/inbox, повтор тех же ciphertext, causal merge | Нет сетевого exactly-once |
| Writer equivocation/две копии admin state | Явного решения нет | Conflict proof → freeze control → проверенное восстановление | Hash-tiebreak/majority без модели не лечат злой owner |
| Участник сохранил старые ключи/plaintext | Предотвратить нельзя | Не получает новые epoch keys после принятого Remove | Старую историю/скриншот не отозвать |
| Device/backup скомпрометирован | Transport/content encryption | Отзыв device, новые epochs, отдельный archive key | Украденный архив/authority root может быть раскрыт |
| DiskFull/power loss/cancel | WAL/FULL, profile lock | Атомарный crypto+outbox commit, ACK только после store | Flush требует честной ОС/носителя; все копии могут погибнуть |
| Тысячи Sybil identities | Частичные connection/rate caps | Capabilities + per-issuer и global resource ceilings | Не доказательство уникальности людей |
| Slow recipient/network | Некоторые bounded очереди | Приоритеты, fair scheduling, resumable chunks, media drop | Задержки/потери realtime возможны |
| Video storm/восемь screens | Малый mesh, packet caps | AV admission, layer reduction, explicit SFU budget | Ресурс uplink/CPU нельзя отменить протоколом |
| SFU/relay отказал во время звонка | Reconnect/несколько путей | Standby lease, endpoint rebind/keyframe, bounded overlap | Небольшой разрыв и потеря кадров допустимы |

## 19. Версии протоколов и миграция

Сохранять отдельные пространства `/volna/.../1` legacy и новые `/volna/.../2`.
Новый capability handshake объявляет версии, максимумы и функции без downgrade
на известную небезопасную policy. Незнакомая mandatory функция → явный отказ,
не молчаливый обход ACL. MLS wire format не переопределять собственным JSON.

0.4 room с постоянным ключом не становится MLS-группой через изменение поля
version. Миграция — явное создание нового ConversationId/состава, проверенное
связывание старых identities и опциональный read-only legacy archive. Старый
invite не выдаёт автоматически новую MLS membership. Сохранённые старые ключи
нельзя объявить отозванными задним числом.

Proposed transport protocols: `identity/2`, `join/2`, `control/2`, `sync/2`,
`replica/1`, `blob/1`, `receipt/1`, `call-control/2`, `media-datagram/1`.
Для каждого нужны exact codecs, max encoded/decoded sizes, authentication context,
feature negotiation, replay/idempotency правила и fuzz vectors до enable.

## 20. Вертикальные этапы и приёмка

| Этап [ПРОЕКТ] | Рабочий вертикальный результат | Условия приёмки |
|---|---|---|
| V0: зафиксировать 0.4 | Фактическая baseline, список gaps, воспроизводимые fixtures | Source/exe hashes; существующие tests/runtime отчёты отдельно; новые возможности не отмечены implemented |
| V1: core/API/outbox | Два peer, offline Send, restart, delivery; UI только consumer | Kill до/после каждого commit/ACK; тот же LogicalOpId не дублирует эффект; rejected command сохраняет draft; unrelated error не сбрасывает pending |
| V2: ресурс и encrypted replicas | Sender + два реально согласившихся suppliers + offline recipient | total 1/3,2/3,3/3 и remote 0/2,1/2,2/2 отображаются честно; потеря sender/одного supplier; DiskFull/lease expiry/repair; helper не имеет room keys; quotas соблюдаются |
| V3: MLS новые группы | Три пользователя, два устройства одного, standard library | Candidate dependency/static audit; actual Windows target build; provider/outbox atomicity; Add/Remove/Update/duplicate/crash vectors; независимый crypto review |
| V4: authority/partition | Owner offline chat, delayed membership, revoke, conflict | Старое сообщение за accepted cut не становится новым; removed device не decrypt E+1; неизвестный revoke явно ограничен; owner equivocation вызывает freeze, а не tiebreak |
| V5: discovery independence | Два независимо управляемых operator профиля и native fallback | N0 blocked; operator A failure; fresh/cached/cold tickets; две реальные сети и CGNAT; ни один общий оператор не является обязательным для уже настроенного профиля |
| V6: measured AV | Voice/camera/screen mesh с явным admission | Физические устройства, headphones/echo, 4 и 8 peers, loss/reorder/RTT; helper traffic measured; никакого auto-capture; relay loss и reuse keys tests |
| V7: recovery | Потеря устройства, read-only archive restore, new-device rejoin | Не клонируется live ratchet; старое устройство отозвано; неверный/утраченный recovery key не обходится; версии/неполные archives отвергаются |
| V8: SFU только при необходимости | Один publish, subscribed forwarding, SFrame endpoints | Реальный egress/CPU budget, browser capability evidence, sender/counter safety, no SFU decryption, operator failover без обещания zero-gap |

Пример quality targets для V6 после выбора тестового оборудования: audio-only
8 peers при заданных 80 ms RTT/1% packet loss; p95 mouth-to-ear <400 ms через
relay; packet/queue age и drop counters измерены. Это **цели для опровержения и
пересмотра**, не результат существующих smoke и не WAN гарантия. Условия теста,
источники, длительность и аппаратные ресурсы входят в отчёт. 10-секундный
synthetic media smoke не заменяет часовой разговор или две реальные CGNAT сети.

## 21. Решения, которые надо принять до реализации следующего этапа

1. **Продуктовый состав MVP:** публичные каналы одного состава или сразу private
   channels/DM; от этого зависят число MLS-групп и стоимость membership changes.
2. **History policy:** старые сообщения новым участникам автоматически или только
   после явного archive export; срок offline catch-up и archive retention.
3. **Владелец control authority:** какой user/root anchor, где offline recovery,
   как переносится единственный writer без двух одновременно действующих копий.
4. **Provider/storage transaction:** доказанный API/adapter для OpenMLS 0.9.2 и
   outbox; несовместимость означает новый spike, не обход через самодельный MLS.
5. **Настоящие operator nodes:** кто предоставляет два независимых домена/узла,
   их физический ресурс и обновления; иначе independence остаётся незакрытым gap.
6. **K и бюджеты:** участники-only либо opt-in blind helpers; реальные quotas,
   retention, стоимость ежедневного трафика, подтверждение независимости suppliers.
7. **AV граница:** сколько одновременных камер/screens на целевых устройствах;
   какой SFU/provider и browser SFrame API проходят измерения.
8. **Recovery format/library и key custody:** отдельный проверенный provider,
   OS vault, offline secret, UX потери ключа; без обещания восстановления без секрета.
9. **Compatibility policy:** срок жизни legacy 0.4, версии приглашений, явное
   создание новых conversations вместо тихой миграции доверия.

До закрытия этих решений интерфейс может моделировать состояния, но не показывать
несуществующие обещания K copies, чтения, revocation, независимых операторов или SFU.

## 22. Привязка фактической базы к снимку

Рассмотрены локальные модули и документы; это архитектурное чтение, не полный
security review. Часть transport/audio/bridge кода ранее написана этим автором;
она не названа независимо проверенной. Все новые состояния и пределы этого
предложения требуют отдельной реализации и проверки другим reviewer.

| Файл текущего проекта | SHA-256 |
|---|---|
| `src/engine.rs` | `D218791B36CC2117E1201E9E8BB01A508706BC865F41CC151DD4811644CB6D85` |
| `src/model.rs` | `7E3ECC4A25649FEB3492064ADBC111DD9FA491F1F5BAA22F466C845E3E8299D8` |
| `src/crypto.rs` | `A8EF8BA58A821CB46D0F54C4AC39C14E8A546A4D88D8F097CB07136417B21099` |
| `src/storage.rs` | `0584CC67613A2DBEC8611B4F7FF31DCA74E4B3B606DEAE55D580B7DA74257F46` |
| `src/network.rs` | `E15134755C64D37A762E5D94B174C4297103CCCCF3764E9E1DE2DDAAD559C94C` |
| `src/auto_transport.rs` | `468325FA08ECB24AF313BF00CD503A31C74906E9BADDA45F8DC0E8159A4AD630` |
| `src/calls.rs` | `160BE40F0E791D32A7188AEC826E7C27804BEBD95D9E71BDB0EB4645FA3C1E71` |
| `src/rtc_tunnel.rs` | `E1617F32ECC8E35189B9CB1A8B6E4652DB3332D4AD3E2B57959197DCBCD93131` |

Основные первичные внешние источники: RFC 9420 и RFC 9750; официальный OpenMLS
Book и crates.io metadata конкретной версии; RFC 9605 с обновлением RFC 10079;
Iroh 1.6 API и публичная relay policy; документация SQLite; W3C Encoded Transform
как work in progress; age format как кандидат архива. Ссылки стоят рядом с
соответствующими утверждениями. Отчёт не утверждает запуск стороннего сканера,
аудит всех dependency sources или готовность production развёртывания.
