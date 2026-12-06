# Проверка Windows0.5.0 alpha

Это запись состояния на этапе подготовки `v0.5.0-alpha.1`, а не переименование
старых0.4 проверок. Windows x64, доверенный Rust1.92.0 GNU/MinGW. Координатор
отдельно фиксирует SHA-256 финальных EXE/ZIP и результаты после сборки payload.
Старый успех на другом бинарнике не подтверждает текущий пакет.

Уже фактически выполнено координатором и перечитано автором упаковки:

- Main unit/domain:69 PASS (53unit+16domain),
  `artifacts/windows-0.5.0-unit-tests-cached.log`.
- Main release build: PASS, `artifacts/windows-0.5.0-build.log`.
- Setup pure unit:3 PASS, `artifacts/windows-0.5.0-setup-tests.log`.
- Target license assembly:473 Windows normal/build components,205 lock-only,
  SHA-256 всех473 Cargo архивов проверены; полные тексты и11 исходных архивов для
  явно помеченного standard MIT fallback собраны. Это инвентаризация/coverage,
  не независимая юридическая гарантия. Свидетельство:
  `artifacts/windows-licenses-final/THIRD_PARTY_COMPONENTS.json`.

Имена логов указывают на evidence в рабочей копии координатора. Они не обещают
наличие приватных/внутренних артефактов в публичном исходном архиве; результаты
финальной приёмки выпуска должны быть опубликованы координатором отдельно.

На момент этой записи **NOT_RUN автором упаковки**: финальная сборка setup с
payload, проверка запуска итогового EXE, install/reinstall/update/rollback/uninstall,
реальные HKCU/COM/KnownFolder интеграции, новый визуальный UI smoke, реальные
устройства и сеть друга. Root выполняет финальные сценарии после freeze;
данная запись не присваивает им PASS заранее.

Перед выпуском требуются отдельные результаты:

| Gate | Что проверяется |
|---|---|
| packageInstall | Final setup, isolated clean install/reinstall/uninstall, sentinels, changed files, profile preservation |
| updateRollback | Distinct versions, previous/active switch, interrupted/changed input; backup boundary |
| desktopUI | New native/media layouts, both themes, keyboard, narrow/DPI and explicit capture lifecycle |
| osPermissions | asInvoker, no admin/autostart/firewall changes; selected shortcut/HKCU integration |
| distributionTrust | Actual hashes/imports/payload, unsigned disclosure, exact license bundle, no secrets |
| independentReview | Separate reviewer of the frozen source/bundle; author self-check is not acceptance |

Физические микрофоны/камеры/мониторы, экранный диктор, все DPI/Windows варианты,
длительная нагрузка и реальный домашний NAT/CGNAT друга остаются непроверенными,
пока не выполнены отдельно. Два локальных процесса и synthetic media этого не доказывают.
