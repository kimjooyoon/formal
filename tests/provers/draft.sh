set -euo pipefail
declare -F fixture_api >/dev/null || exit 1
[[ "$GITHUB_REPOSITORY" == kimjooyoon/formal && "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]] || exit 1
case "$1:$GITHUB_REF" in
  provers:refs/heads/checker)
    tag="checker-$(sed -n 's/^pub const RATTLE_COMMIT.*"\(.*\)";/\1/p' src/rules.rs)"
    [[ "$tag" =~ ^checker-[0-9a-f]{40}$ ]] || exit 1
    files=(target/provers/linux-x86_64.tar.gz target/provers/macos-aarch64.tar.gz)
    notes="AnTT (Apache-2.0) and Z3 5.5.0 (MIT), built by the provers workflow."
    verify=--draft
    ;;
  tool:refs/heads/main)
    tag="tool-$GITHUB_SHA"
    files=("target/tool/formal-$GITHUB_SHA-Linux-X64")
    notes="$GITHUB_SHA"
    verify=--tool-draft
    ;;
  *) exit 1 ;;
esac
repo="repos/$GITHUB_REPOSITORY"
untagged() {
  local refs
  refs=$(fixture_api api "$repo/git/matching-refs/tags/$tag" --template '{{len .}}') || exit 1
  test "$refs" = 0 || exit 1
}
untagged
releases=$(fixture_api api --paginate "$repo/releases?per_page=100" --template '{{range .}}{{.tag_name}}{{"\n"}}{{end}}')
while IFS= read -r existing; do
  [[ "$existing" != "$tag" ]] || exit 1
done <<< "$releases"
fixture_api release create "$tag" --draft --target "$GITHUB_SHA" --title "$tag" --notes "$notes" "${files[@]}"
id=$(fixture_api release view "$tag" --json databaseId --template '{{printf "%.0f" .databaseId}}')
[[ "$id" =~ ^[1-9][0-9]*$ ]] || exit 1
fixture_api api "$repo/releases/$id" | target/release/formal pack "$verify" "target/$1" "$GITHUB_SHA" "$id"
untagged
fixture_api api --method PATCH "$repo/releases/$id" -F draft=false -f make_latest=false --silent
