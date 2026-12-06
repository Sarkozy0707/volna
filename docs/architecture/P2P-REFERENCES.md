# Архитектурные аналоги: Quiet и Jami

Дата: 2026-12-05. Только чтение публичных источников; приложения/чужие скрипты не
запускались, исходники не импортированы. Наличие GitHub README не доказывает
безопасность или полноту функций. Этот разбор дополняет UI comparison.

## Quiet

Репозиторий [TryQuiet/quiet](https://github.com/TryQuiet/quiet), прочитанный commit
`85c2e48268d516c02e54463e61a41769a216072d`. В README заявлен P2P team chat через
Tor с репликацией на устройствах. Полезный принцип — offline доставка требует
непрерывной цепочки доступных держателей данных, а не одного identity/приглашения.
[README](https://github.com/TryQuiet/quiet/blob/85c2e48268d516c02e54463e61a41769a216072d/README.md).

В [C4 source](https://github.com/TryQuiet/quiet/blob/85c2e48268d516c02e54463e61a41769a216072d/c4/workspace.dsl)
разделены desktop UI, state manager, backend, storage и networking. Это хороший
reference для границы presentation/core, без необходимости копировать Node/Tor
стек в Rust. C4/README могут отставать от кода и не считаются исчерпывающей
документацией текущих возможностей.

Текущий [AdmissionCoordinator](https://github.com/TryQuiet/quiet/blob/85c2e48268d516c02e54463e61a41769a216072d/packages/backend/src/nest/admission/admission-coordinator.service.ts)
имеет sessions, attempts, lifecycle/resource scopes и rollback до выделения
attempt. Для Volna полезна явная state machine вступления с отменой и очисткой,
а не набор UI таймеров. [ConnectionsManager](https://github.com/TryQuiet/quiet/blob/85c2e48268d516c02e54463e61a41769a216072d/packages/backend/src/nest/connections-manager/connections-manager.service.ts)
включает P2P и QSS adapters/services: нельзя по рекламной формуле заключить, что
все режимы последнего кода одинаково независимы от вспомогательной инфраструктуры.

Это reference для lifecycle/репликации. Tor/ordered streams и общая P2P идея не
являются доказательством пригодности для наших latency/AV целей. Полного аудита
репозитория или сравнения качества приложений не было.

## Jami

Публичный [jami-daemon](https://github.com/savoirfairelinux/jami-daemon), HEAD при
чтении metadata `556656b39b31e225ca010ce16daa3ae3bc16e415`. Глубокий источник
в этой задаче — официальная [Swarm specification](https://docs.jami.net/developer/jami-concepts/swarm.html),
а не независимый source audit всего daemon.

Swarm описывает conversation как распределённый подписанный журнал, технически
Git repository, с device certificates, membership validation и синхронизацией
после split/merge. Полезен сам принцип: один разговор — отдельный проверяемый
домен данных; история получена от peer, но её полномочия проверяются локально.
Разделяются identity, certificates, discovery и получение истории.

Это не основание запускать Git hooks из чужой истории в Volna: наша верификация
должна быть обычным ограниченным Rust parser/validator без исполнения данных.
Git в качестве формата Jami также не означает, что Volna обязана строить свой
журнал на Git. Noise/transport PFS не заменяет выбранную политику хранения,
эпох и отзыва для нашего сообщения/архива.

Jami не является готовым Rust backend для нашего клиента. Прямой reuse потребует
разбора собственного runtime/native dependencies, протоколов и лицензий; здесь
они не установлены и не допущены к исполнению.

## Что переносится в проект Volna как решение

Из Quiet — явное владение попыткой вступления/отменой и проверяемые предпосылки
асинхронной доставки. Из Jami — локальная верификация conversation history и
разделение разговора/устройства/транспорта. Конкретный проект Volna остаётся
самостоятельным: стандартный MLS-кандидат, явная authority policy, outbox,
K_total/leases, resource budget и versioned UI/core port.
