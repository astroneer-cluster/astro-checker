# astro-checker

아스트로니어 전용 서버의 상태를 확인하고 관리 작업을 실행하는 Rust 서비스입니다. 게임 서버와 네트워크 네임스페이스를 공유하며, 게임 UDP 포트의 바인딩과 루프백 RCON 응답으로 로컬 준비 상태를 판정합니다. 외부 게임 접속은 별도로 확인합니다.

체커 API는 Unix 소켓에서 동작합니다. 관리 작업의 접수와 결과는 SQLite에 저장하며, 상태 및 작업 변경은 SSE로 확인할 수 있습니다.

## 실행 및 확인

워크스페이스의 `servers/<서버이름>/`에서 `compose.yml`과 `compose.checker.yml`을 함께 사용합니다. 체커는 게임의 `Engine.ini`와 `AstroServerSettings.ini`를 `/config`에서 읽습니다. 운영 준비와 INI 설정은 [Compose 헬스체크 실행 가이드](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/server-healthcheck.md#rust-체커-실행)를 참고합니다.

```sh
mkdir -p -m 0700 run checker-data
export CHECKER_UID="$(id -u)" CHECKER_GID="$(id -g)"
docker compose -f compose.yml -f compose.checker.yml up -d --build
curl --unix-socket run/checker.sock http://localhost/status
curl --unix-socket run/checker.sock http://localhost/readyz
```

`astro-checker serve`는 체커 프로세스를 시작하고, `astro-checker health`는 같은 소켓의 `/readyz`를 확인합니다. Compose는 `health`를 컨테이너 헬스체크로 실행합니다. 상태 조회, 플레이어와 저장 목록, 지원하는 RCON 관리 작업은 [SPEC](docs/SPEC.md)에 정리되어 있습니다.

## 개발 검증

이 레포 디렉터리에서 실행합니다.

```sh
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
docker build -t astro-checker:local .
```

- [PRD](docs/PRD.md)에서 기능 요구사항과 수용 기준을 확인합니다.
- [AGENTS.md](AGENTS.md)에서 개발 원칙과 검증 범위를 확인합니다.
