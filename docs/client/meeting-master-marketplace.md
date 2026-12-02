# Meeting Master marketplace release contract

Meeting Master uses the plugin ID `tarobird.meeting-master` and the display
name `上会大师`. The ID matches the plugin publisher's native bundle manifest.

TaroBird discovers the installation entry through the verified official
catalog from #409, which implements #385. Leave the ID absent from the
signed catalog until a compatible stable artifact is publicly available.
A draft, private source tree, or uploaded artifact outside that catalog is
not a listing. There is no built-in card, placeholder, or installation for
this ID.

When the public artifact is ready, the catalog maintainer can add its exact
version, artifact size and SHA-256, permissions, and compatibility to the
[official publishing workflow](official-plugin-catalog-publishing.md).
Use the existing release asset origin and advance the signed catalog version.
On a compatible App and Host, **Refresh catalog** discovers the entry without
an App update. Installation follows the existing permission review and
explicit confirmation.

## Native artifact boundary

The desktop Meeting Master publisher produces platform-specific native
archives. The #409 installer verifies and stores UTF-8 HTML for sandboxed
extensions. A native archive cannot be supplied to that installer as HTML.
Before publishing the native entry, the compatible desktop runtime must
support the approved native artifact and declare that compatibility in the
same signed catalog. Keep the ID absent until that path can install the
actual public artifact. This reservation does not add a second download
origin, a production catalog record, or a copy of the plugin.

## Local acceptance

`client/e2e/official-plugin-catalog.spec.ts` uses the actual Meeting Master ID
with a synthetic HTML artifact and a disposable signing key. One built App,
one Host and one browser session test an omitted entry even with the
synthetic asset reachable, rejection of an invalid signature containing the
entry, discovery and search after a valid refresh, cancellation without an
artifact fetch, and explicit permission confirmation followed by a verified
installation and launch. This is marketplace lifecycle evidence with the
standard installer. It does not exercise native archive installation or
publish any artifact.
