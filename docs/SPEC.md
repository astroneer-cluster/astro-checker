# astro-checker SPEC

## 실행 계약

`astro-checker serve`가 게임과 공유하는 루프백에서 RCON을 조회합니다. `CHECKER_SERVER_ID`로 서버를 식별하고, `CHECKER_CONFIG_DIR`의 INI에서 UDP 포트와 RCON 설정을 읽습니다. `CHECKER_SOCKET`으로 API 소켓을, `CHECKER_STATE_DIR`로 작업 DB의 디렉터리를 지정할 수 있습니다. 기존 Compose는 호스트의 `run/checker.sock`을 사용합니다.

## API와 상태 판정

| 인터페이스 | 계약 |
| --- | --- |
| `GET /status` · `GET /readyz` | `/status`는 검사 시각, UDP 바인딩, RCON 응답, 월드와 준비 상태를 제공합니다. `/readyz`는 로컬 `ready`에 `200`을 반환하고 연속 실패 판정 동안 일시적으로 유지될 수 있습니다. |
| `GET /players` · `GET /saves` | 현재 세션의 플레이어와 저장 목록을 반환합니다. 검증된 응답이 없으면 `503`입니다. |
| `GET /rcon/statistics` · `GET /rcon/players` · `GET /rcon/commands` | 전체 통계, 플레이어 이력, 지원 명령 목록을 반환합니다. |
| `POST /actions` · `GET /operations/{id}` · `GET /events` | 운영자 요청을 SQLite 작업으로 기록하고 작업 결과 및 SSE 이벤트를 제공합니다. `Idempotency-Key`는 필수입니다. |

라우터의 새 기동 완료 판정에는 `/status`가 기대한 서버와 현재 게임의 기동 이후 검사인지 확인하고, `local.state=ready`, `udp_bound=true`, `rcon_responded=true`, 비어 있지 않은 `world.name`을 함께 적용합니다.

현재 작업 API는 Unix 소켓의 피어 UID를 사용합니다. K3s용 내부 HTTPS 또는 인증된 HTTP 인터페이스를 추가할 때는 `astro-api`의 관리 요청 권한과 `astro-router`의 헬스 읽기 권한을 나눕니다. 기존 Unix 소켓 운영 계약을 유지합니다.

## 소스 경계와 검증

현재 `src/monitor.rs`가 상태 수집, `actions.rs`와 `operations.rs`가 작업 실행·저장, `rcon.rs`와 `web.rs`가 외부 경계를 담당합니다. 다음 변경에서 상태 판정과 작업 정책을 순수 도메인으로 분리하고, 유스케이스에서 RCON·SQLite·HTTP 어댑터를 포트로 사용하도록 점진적으로 정리합니다. RCON 통신 경계, 준비 판정, 작업 중복과 복구는 기존 테스트를 실행합니다.

서버 빌드별 명령과 제한 사항은 [통합 RCON 문서](../../astroneeer-cluster/docs/rcon-reference.md)에 있습니다.
