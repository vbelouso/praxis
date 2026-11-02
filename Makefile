CONTAINER_ENGINE ?= $(shell if command -v podman >/dev/null 2>&1; then printf podman; elif command -v docker >/dev/null 2>&1; then printf docker; fi)
QUAY_REGISTRY ?= quay.io
QUAY_NAMESPACE ?= vbelouso
IMAGE_REPOSITORY ?= praxis-workflow-delegation
IMAGE ?= $(if $(QUAY_NAMESPACE),$(QUAY_REGISTRY)/$(QUAY_NAMESPACE)/$(IMAGE_REPOSITORY),$(IMAGE_REPOSITORY))
TAG ?= dev

CONTAINERFILE := extensions/workflow-delegation-filter/tests/e2e/openshift/Containerfile.workflow-delegation
RUNTIME_MANIFEST := .build/runtime/Cargo.toml
RUNTIME_LOCK := .build/runtime/Cargo.lock

ifeq ($(strip $(CONTAINER_ENGINE)),)
$(error Podman or Docker is required; install one or set CONTAINER_ENGINE)
endif

.DEFAULT_GOAL := help
.PHONY: help binary prepare-container container-image image

help: ## Display available targets
	@grep -E '^[a-zA-Z_-]+:.*## .*$$' $(MAKEFILE_LIST) | sort | awk 'BEGIN {FS = ":.*## "}; {printf "\033[1;36m%-24s\033[0m %s\n", $$1, $$2}'
	@echo "Podman is preferred; Docker is selected when Podman is unavailable."
	@echo "Image defaults: $(IMAGE):$(TAG)"

binary: ## Build target/debug/praxis locally
	python3 scripts/build-praxis.py

prepare-container: ## Prepare Praxis source and lockfile for an image build
	python3 scripts/build-praxis.py --prepare-only
	@if [ ! -f "$(RUNTIME_LOCK)" ]; then \
	  cargo generate-lockfile --manifest-path "$(RUNTIME_MANIFEST)"; \
	fi

container-image: prepare-container ## Build the container image locally
	$(CONTAINER_ENGINE) build \
	  -f "$(CONTAINERFILE)" \
	  -t "$(IMAGE):$(TAG)" \
	  .

image: container-image ## Alias for container-image
