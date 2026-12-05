# Texture upload completion on the COPY queue

VIctory's optional `VICTORY_UPLOAD_AHEAD` path published a texture descriptor after a failed copy. A graphics list could also record a second upload when its wait expired while the COPY queue still owned the texture.

The [patch](victory-v2.3-copy-queue.patch) publishes the descriptor only after the copy fence reaches the submitted value. If recording fails before submission, the worker retries the batch once with fresh command objects. A failed submission or an unconfirmed fence uses the existing GPU failure path while the batch still holds its resources. Graphics lists and the bake drain check for pending copies before proceeding.

Apply the patch at the root of VIctory-NVIDIA `64d4931b3dd90305134512b805fc98f04119fb6e`, after applying the cumulative `arc-fixes-v2.2.patch` and incremental `arc-fixes-v2.3.patch` from the [B580 releases](https://github.com/dengarIicdk/victory-arc-b580/releases). The patch applies to `crates/victory-gpu/src/texture/ahead.rs`.

```powershell
$arcLabPatch = 'C:\path\to\ArcLab\launcher\patches\victory-v2.3-copy-queue.patch'
git apply --check $arcLabPatch
git apply $arcLabPatch
cargo build --release --locked -p victory --features xess
```

The Series X diagnostic runtime built in release mode. Three focused tests passed on the B580 in a test-only checkout with five unrelated stale tests excluded. The tests verify a texture upload by reading its BC7 bytes back, check that the drain waits for pending callbacks, and reject pending and device-removed fences.

The Series X captures of black triangles came from a profile with no ahead-upload activity. Validation of the rendered scene requires a separate frame comparison.
