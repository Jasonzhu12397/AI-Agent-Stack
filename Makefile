COMPOSE=docker compose --env-file .env -f deploy/docker-compose.yml

.PHONY: dev dev-kms down logs test lint verify verify-rust rust-test version release-notes

# Local-only Vault key-custody profile. The development Vault server is not a
# production KMS; see deploy/kms/README.md.
dev-kms:
	VAULT_DEV_ROOT_TOKEN_ID=$${VAULT_DEV_ROOT_TOKEN_ID:-$$(openssl rand -hex 16)} \
	docker compose --env-file .env \
	  -f deploy/docker-compose.yml \
	  -f deploy/docker-compose.kms.yml \
	  --profile kms up --build

dev:
	@test -f .env || cp .env.example .env
	$(COMPOSE) up --build

down:
	$(COMPOSE) down

logs:
	$(COMPOSE) logs -f api worker

test:
	python -m pytest

lint:
	ruff check .

verify:
	ruff check .
	python -m pytest -q
	cd apps/web-studio && npm test && npm run build

rust-test:
	cd apps/rust-api && cargo fmt --all -- --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked

verify-rust: rust-test

version:
	@python -c "from packages.version import project_version; print(project_version())"
