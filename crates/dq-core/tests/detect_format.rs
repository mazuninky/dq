//! `detect` by the start of a file name: `Dockerfile.<anything>` and
//! `Containerfile.<anything>` are Dockerfiles, unless the extension names a
//! format of its own.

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
        "dockerfile.PROD",
        "CONTAINERFILE.dev",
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
