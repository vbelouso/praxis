CONTAINER_ENGINE ?= $(shell if command -v podman >/dev/null 2>&1; then printf podman; elif command -v docker >/dev/null 2>&1; then printf docker; fi)
QUAY_REGISTRY ?= quay.io
QUAY_NAMESPACE ?= vbelouso
IMAGE_REPOSITORY ?= praxis-workflow-delegation
IMAGE ?= $(if $(QUAY_NAMESPACE),$(QUAY_REGISTRY)/$(QUAY_NAMESPACE)/$(IMAGE_REPOSITORY),$(IMAGE_REPOSITORY))
TAG ?= dev

CONTAINERFILE := Containerfile
RUNTIME_MANIFEST := .build/runtime/Cargo.toml

.DEFAULT_GOAL := help
.PHONY: help binary check-container-engine prepare-container container-image image

help: ## Display available targets
	@grep -E '^[a-zA-Z_-]+:.*## .*$$' $(MAKEFILE_LIST) | sort | awk 'BEGIN {FS = ":.*## "}; {printf "\033[1;36m%-24s\033[0m %s\n", $$1, $$2}'
	@echo "Podman is preferred; Docker is selected when Podman is unavailable."
	@echo "Image defaults: $(IMAGE):$(TAG)"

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
