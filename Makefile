# Build and publish the Praxis runtime and ACME workload images.
CONTAINER_ENGINE ?= $(shell if command -v podman >/dev/null 2>&1; then printf podman; elif command -v docker >/dev/null 2>&1; then printf docker; fi)
QUAY_REGISTRY ?= quay.io
QUAY_NAMESPACE ?= vbelouso
IMAGE_REPOSITORY ?= praxis-workflow-delegation
IMAGE ?= $(if $(QUAY_NAMESPACE),$(QUAY_REGISTRY)/$(QUAY_NAMESPACE)/$(IMAGE_REPOSITORY),$(IMAGE_REPOSITORY))
A2A_IMAGE_REPOSITORY ?= workflow-delegation-a2a
A2A_IMAGE ?= $(if $(QUAY_NAMESPACE),$(QUAY_REGISTRY)/$(QUAY_NAMESPACE)/$(A2A_IMAGE_REPOSITORY),$(A2A_IMAGE_REPOSITORY))
TAG ?= $(shell git rev-parse HEAD)
PRAXIS_TAG ?= $(TAG)
A2A_TAG ?= $(TAG)

CONTAINERFILE := Containerfile
RUNTIME_MANIFEST := .build/runtime/Cargo.toml
PRAXIS_IMAGE_REF = $(IMAGE):$(PRAXIS_TAG)
A2A_IMAGE_REF = $(A2A_IMAGE):$(A2A_TAG)

.DEFAULT_GOAL := help
.PHONY: help binary check-container-engine prepare-container \
        image image-a2a images push push-a2a push-images \
        publish publish-a2a publish-images image-refs container-image a2a-image

help: ## Display available targets and image settings
	@awk 'BEGIN {FS = ":.*## "} /^##@ / {printf "\n%s\n", substr($$0, 5)} /^[a-zA-Z0-9_-]+:.*## / {printf "  %-24s %s\n", $$1, $$2}' $(MAKEFILE_LIST)
	@printf '\nContainer engine: %s (Podman preferred, Docker fallback)\n' "$(CONTAINER_ENGINE)"
	@printf 'Praxis image: %s\nACME image:   %s\n' "$(PRAXIS_IMAGE_REF)" "$(A2A_IMAGE_REF)"
	@printf 'Overrides: CONTAINER_ENGINE, QUAY_REGISTRY, QUAY_NAMESPACE, TAG, PRAXIS_TAG, A2A_TAG\n'

##@ Local Binary
binary: ## Build target/debug/praxis locally
	python3 scripts/build-praxis.py

check-container-engine:
	@test -n "$(CONTAINER_ENGINE)" || { \
	  echo "Podman or Docker is required; install one or set CONTAINER_ENGINE" >&2; \
	  exit 1; \
	}

prepare-container: check-container-engine ## Prepare the pinned Praxis source and lockfile
	python3 scripts/build-praxis.py --prepare-only
	cargo metadata --manifest-path "$(RUNTIME_MANIFEST)" --format-version 1 > /dev/null

##@ Build Images Locally
image: prepare-container ## Build the Praxis image
	$(CONTAINER_ENGINE) build \
	  -f "$(CONTAINERFILE)" \
	  -t "$(PRAXIS_IMAGE_REF)" \
	  .

image-a2a: check-container-engine ## Build the ACME A2A image
	$(CONTAINER_ENGINE) build \
	  -f "demo/app/Containerfile" \
	  -t "$(A2A_IMAGE_REF)" \
	  demo/app

images: image image-a2a ## Build both images

##@ Push Existing Local Images
push: check-container-engine ## Push the local Praxis image without rebuilding
	$(CONTAINER_ENGINE) push "$(PRAXIS_IMAGE_REF)"

push-a2a: check-container-engine ## Push the local ACME image without rebuilding
	$(CONTAINER_ENGINE) push "$(A2A_IMAGE_REF)"

push-images: push push-a2a ## Push both local images without rebuilding

##@ Build and Push Images
publish: image ## Build and push the Praxis image
	$(CONTAINER_ENGINE) push "$(PRAXIS_IMAGE_REF)"

publish-a2a: image-a2a ## Build and push the ACME image
	$(CONTAINER_ENGINE) push "$(A2A_IMAGE_REF)"

publish-images: publish publish-a2a ## Build and push both images

##@ Deployment References
image-refs: ## Print the configured image references as Helm values
	@printf 'images:\n  praxis: "%s"\n  app: "%s"\n' "$(PRAXIS_IMAGE_REF)" "$(A2A_IMAGE_REF)"

# Preserve previously documented build target names.
container-image: image
a2a-image: image-a2a
