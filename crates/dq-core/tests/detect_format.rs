//! `detect` by the start of a file name: `Dockerfile.<anything>` and
//! `Containerfile.<anything>`, the prefix spelled so, are Dockerfiles, unless
//! the extension names a format of its own.

use camino::Utf8Path;
use pretty_assertions::assert_eq;

fn format_of(name: &str) -> Option<&'static str> {
    dq_core::detect(Utf8Path::new(name)).map(dq_core::Format::name)
}

/// Was: the extension alone decided, so `Dockerfile.alpine` had no format.
#[test]
fn the_format_of_dockerfile_dot_anything_is_dockerfile() {
    for name in [
        "Dockerfile.alpine",
        "Containerfile.alpine",
        "Dockerfile.PROD",
        "docker/Dockerfile.alpine",
        "Dockerfile.x",
        // Only the last extension can tell.
        "Dockerfile.json.alpine",
    ] {
        assert_eq!(format_of(name), Some("dockerfile"), "{name}");
    }
}

#[test]
fn a_telling_extension_is_the_format_of_a_dockerfile_name() {
    for (name, format) in [
        ("Dockerfile.json", "json"),
        ("Containerfile.YML", "yaml"),
        ("Dockerfile.dockerignore", "ignore-list"),
    ] {
        assert_eq!(format_of(name), Some(format), "{name}");
    }
}

/// The whole name, and the extension, in any case.
#[test]
fn the_bare_name_and_the_extension_are_dockerfiles_in_any_case() {
    for name in [
        "Dockerfile",
        "dockerfile",
        "Containerfile",
        "app.dockerfile",
        "app.Dockerfile",
    ] {
        assert_eq!(format_of(name), Some("dockerfile"), "{name}");
    }
}

/// `dockerfile.rs` is source code.
#[test]
fn a_prefix_spelled_otherwise_is_no_dockerfile() {
    for name in [
        "dockerfile.rs",
        "dockerfile.go",
        "dockerfile.dev",
        "containerfile.prod",
        "DOCKERFILE.dev",
        "crates/dq-core/src/dockerfile.rs",
    ] {
        assert_eq!(format_of(name), None, "{name}");
    }
}

#[test]
fn a_name_that_only_looks_like_a_dockerfile_has_no_format() {
    for name in [
        "Dockerfile.",
        "Containerfile.",
        "MyDockerfile.alpine",
        "Dockerfile-alpine",
        "Dockerfiles.alpine",
        "Dockerfile.d/alpine",
    ] {
        assert_eq!(format_of(name), None, "{name}");
    }
}
