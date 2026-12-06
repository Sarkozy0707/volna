# Контракт медиапанели 0.6

Базовый loopback API /api/attach,state,events,command,health сохраняет ограничения
из MEDIA-CONTRACT-0.2.md: bearer256bit во fragment, exactHost/Origin, одна client
lease12сек в headless/browser режиме,96КиБ body, bounded handlers/commands/events, никаких chat keys/history.
Старый документ описывает только базовый API, изменения ниже относятся к0.3.

Встроенный native host использует выданный exact client UUID и живой отзывный
NativeHostLease без TTL fallback. Короткая пауза renderer не завершает звонок;
старый/отозванный владелец не может заново attach. HTTP команда несёт client+epoch
или текущий switching-ticket и проверяется ядром повторно перед эффектами.

## Настройка маршрута

По умолчанию media_route="p2p". Новый command:

```json
{"op":"media_route","route":"p2p"}
{"op":"ice_config","servers":[{"urls":["stun:USER_HOST:3478"],"username":"","credential":""}],"relay_only":false}
```

Допустимы route p2p/direct. Менять настройки можно только вне звонка. Старый
ice_servers{urls:string[]} поддерживается для совместимости со STUN-only командами.
ICE servers теперь object[] по WebRTC форме, до4 серверов/4URL, строгие поля и длины.
TURN необязателен и требует credentials; в основном P2P режиме iceServers=[] независимо
от advanced ICE настроек. Секреты ICE не сохраняются в profile/history/invites.

CallView дополнен media_route, relay_only, ice_servers:object[] и network:
relays[],reserved_relays,direct_connections,relayed_connections,status,
connection_routes:[{peer,address,relayed,transport,path}],tunnel_sent,tunnel_received,
tunnel_sent_bytes,tunnel_received_bytes. Счётчики tunnel — UDP датаграммы и payload
байты; received считается после проверки и успешной передачи хотя бы в один local
browser endpoint. Счётчики cumulative на запуск процесса, не обещание доставки RTP.

В0.4 NetworkView также содержит auto_enabled,auto_ready,auto_status,auto_endpoint,
auto_mode и mixed_connections. transport="automatic" обозначает Iroh carrier,
path="direct|relay|mixed|connecting" — агрегат текущих наблюдаемых Iroh соединений
данного peer. Unknown не учитывается как direct. Это диагностика peer, не точная
привязка каждого parallel carrier к каждому native ConnectionId. RoomView.connection
содержит phase,detail,can_call,can_retry; ready требует проверенной синхронизации,
can_call разрешает открыть имеющийся voice channel и ждать собеседника.
CLI script команды `auto_network{enabled:bool}` и `retry{room:string}`
позволяют переключить автоматический интернет вне звонка и повторить подключение.

## P2P медиатуннель

SDP/ICE продолжают передаваться только как authenticated group-encrypted signals.
Локальные candidate порты регистрируются только из авторизованного browser command.
После проверки удалённого сигнала engine переписывает UDP ICE/SDP endpoints на
proxy конкретной пары peer/session на127.0.0.1 и до7 фактических собственных IPv4; TCP ICE в этом режиме не
используется. ICE credentials/fingerprint/ufrag и negotiation generations сохраняются.

Proxy получает настоящий локальный browser UDP, сверяет IP со списком фактических
локальных listener interfaces (relay/public addresses сюда не включаются), порт —
с локально зарегистрированным ICE. Он никогда не резолвит удалённые mDNS имена и
не выбирает UDP destination из удалённого сообщения. Наблюдённых endpoints до8. Каждый ответ уходит с того же принимающего локального
сокета/IP/порта; wildcard bind и удалённые адреса не используются. Исчезнувшие
интерфейсы удаляются из текущего набора listener адресов; до8сокетов на peer.

Непрозрачные STUN/DTLS/SRTP пакеты идут через /volna/rtc-tunnel/1 request-response
поверх конечного Noise/QUIC transport, включая добровольные circuit relay. DTO:
room, session отправителя, target_session получателя, datagrams:byte[][]. Вход:
проверенный transport PeerId, текущие room/channel membership и обе call session.
До32 датаграмм/48КиБ raw payload,160КиБ CBOR limit,4inflight/peer,8peers,
2048датаграмм/2МиБ за секунду на authenticated activepeer. На localproxy очереди
256КиБ/256пакетов с TTL250мс; пакеты больше48КиБ явно теряются, fragmentation нет.

Leave, session replacement, presence timeout, потеря lease закрывают proxy sockets
и очереди. Поздние сессии отклоняются. Browser end-to-end DTLS/SRTP сохраняется;
relay пересылает зашифрованные байты, расшифровка/запись медиа вRust не выполняется.
В0.4 те же протоколы работают через Iroh carrier с прямым либо публичным relay путём;
переносчик не меняет browser SRTP и не требует отдельной конфигурации ICE.

## Проверка

p2p_media_smoke.mjs требует route=p2p, no ICE servers, all policy, выбранный remote
ICE на фактическом собственном proxy адресе, декодированные camera/screen и растущие audio/video RTP counters.
Одновременно проверяются relayed Rust routes и устойчивый прирост tunnel payload
после ICE. Это исключает ложный PASS, когда через proxy прошли только STUN checks.
Прямой WebRTC режим отдельно проверяется media_smoke.mjs. Физический CGNAT этим не
эмулируется и не объявляется проверенным. Реальные отчёты — artifacts/final-evidence.json.
