# Volna 0.5.0 alpha.1 — проверка выпуска

Windows10/11 x64, unsigned friend-test prerelease. Дата:2026-12-06.

На точном приложении SHA-256 `f80476c6f3beac1b5532f1e03a7b1f63d08ad24e697d89907cbb62537b395d1a` выполнены:

- 69 Rust unit/domain tests;3 installer unit tests.
- Настоящие native framebuffers Signal/Daylight и сохранение темы после перезапуска.
- Два отдельных тестовых профиля: исходное приглашение, двусторонний чат, перезапуск каждого и обоих, новый участник по первоначальному приглашению.
- Публичный N0 relay: прямые Iroh IP paths/mDNS отключены для проверки; реальный WebRTC/SRTP с синтетическими audio/camera/screen декодируется в обе стороны.
- Сетка/голос и обе темы,390px доступ к устройствам без overflow, переключение вида без замены источников,35сек muted idle и возобновление audio, Leave/focus и остановка tracks.

Финальный установщик проверен в изолированном UUID-каталоге: каждый установленный файл и helper совпадает с payload manifest; повторная установка идемпотентна; работающий собственный app блокирует update; traversal manifest отклонён; два различных0.5.0 package variants переключаются/откатываются; удаление сохраняет профильный sentinel и чужие/изменённые файлы. Это проверка активации версий, не миграция0.4→0.5 и не гарантия совместимости будущих схем. Unprivileged symlink creation недоступна на хосте(winerror1314); отдельная настоящая directory junction создана в собственном тестовом каталоге и отклонена без изменения её цели.

| Файл | SHA-256 |
|---|---|
|Volna-Setup-0.5.0-windows-x64.exe|1fc7d6fa48cbf63c3f3e4d0441924b4bc7f05941941555c253ef3a7e82fe9f0c|
|Volna-0.5.0-windows-x64.zip|6f01b79f21ac6b0e3f550b954ffc42dde706deab0e7c74dd7218113034250236|
|SHA256SUMS.txt|a5593bd7c83e08d9cd6674ac0984b339c6b6f3fd9bbb38d0fe88ae87b0bd65a8|

PE imports app/setup требуют только системные Windows DLL; GNU runtime DLL отдельно не нужен. Пакеты содержат notices/index/source archive11 явно помеченных MIT fallback components,473 target components/205 lock-only. Это coverage источников/условий, не полный security/legal audit.

Выполнено отдельное ограниченное source/security review: corrected browser fallback(Edge required) и30s stale loopback-destination expiry; пакеты и публичные source files проверяются отдельно от внутренних отчётов.

Не проверены: два физических компьютера/домашних NAT/CGNAT, физические микрофоны/камеры/системный screen picker, чистая Windows VM, все DPI/экранный диктор,8 пользователей и длительная потеря/нагрузка. Публичный relay smoke на одном ПК не выдаётся за эти проверки. Нет сертификата code signing.

Обычная установка также выполнена в ранее отсутствующий per-user каталог Programs/Volna: реальный COM ярлык меню «Пуск», HKCU DisplayVersion/UninstallString и SHA приложения проверены. Существующий профиль не открывался. Проверка не подтверждает необследованные Windows версии/политики организации; Desktop-ярлык и интерактивный системный экран удаления отдельно не запускались.

## Настоящий интерфейс

Ниже app-owned framebuffers с отдельным тестовым профилем; в них нет личной переписки.

![Signal](screenshots/signal-native.png)

![Daylight](screenshots/daylight-native.png)

[Как установить](INSTALL.md) · [Проверка с другом](FRIEND-TEST.md)
