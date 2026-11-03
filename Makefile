CONTAINER_ENGINE ?= $(shell if command -v podman >/dev/null 2>&1; then printf podman; elif command -v docker >/dev/null 2>&1; then printf docker; fi)
QUAY_REGISTRY ?= quay.io
QUAY_NAMESPACE ?= vbelouso
IMAGE_REPOSITORY ?= praxis-workflow-delegation
IMAGE ?= $(if $(QUAY_NAMESPACE),$(QUAY_REGISTRY)/$(QUAY_NAMESPACE)/$(IMAGE_REPOSITORY),$(IMAGE_REPOSITORY))
A2A_IMAGE_REPOSITORY ?= workflow-delegation-a2a
A2A_IMAGE ?= $(if $(QUAY_NAMESPACE),$(QUAY_REGISTRY)/$(QUAY_NAMESPACE)/$(A2A_IMAGE_REPOSITORY),$(A2A_IMAGE_REPOSITORY))
TAG ?= $(shell git rev-parse HEAD)

CONTAINERFILE := Containerfile
RUNTIME_MANIFEST := .build/runtime/Cargo.toml

.DEFAULT_GOAL := help
.PHONY: help binary check-container-engine prepare-container container-image image a2a-image

help: ## Display available targets
	@grep -E '^[a-zA-Z0-9_-]+:.*## .*$$' $(MAKEFILE_LIST) | sort | awk 'BEGIN {FS = ":.*## "}; {printf "\033[1;36m%-24s\033[0m %s\n", $$1, $$2}'
	@echo "Podman is preferred; Docker is selected when Podman is unavailable."
	@echo "Praxis image: $(IMAGE):$(TAG)"
	@echo "A2A image: $(A2A_IMAGE):$(TAG)"

binary: ## Build target/debug/praxis locally
	python3 scripts/build-praxis.py

check-container-engine:
	@test -n "$(CONTAINER_ENGINE)" || { \
	  echo "Podman or Docker is required; install one or set CONTAINER_ENGINE" >&2; \
	  exit 1; \
	}

prepare-container: ## Prepare Praxis source and lockfile for an image build
	python3 scripts/build-praxis.py --prepare-only
	cargo metadata --manifest-path "$(RUNTIME_MANIFEST)" --format-version 1 > /dev/null

container-image: check-container-engine prepare-container ## Build the container image locally
	$(CONTAINER_ENGINE) build \
	  -f "$(CONTAINERFILE)" \
	  -t "$(IMAGE):$(TAG)" \
	  .

image: container-image ## Alias for container-image

a2a-image: check-container-engine ## Build the ACME A2A demo image locally
	$(CONTAINER_ENGINE) build \
	  -f "demo/app/Containerfile" \
	  -t "$(A2A_IMAGE):$(TAG)" \
	  demo/app
