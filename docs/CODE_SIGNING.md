# Code signing policy

**Status: not in effect.** The project has not been accepted by SignPath Foundation, and the released files are
not Authenticode-signed. The text below describes how signing will work if an application is accepted.

Free code signing provided by SignPath.io, certificate by SignPath Foundation

## Team roles

| Role | Who |
| --- | --- |
| Committers and reviewers | [StrongeGurke](https://github.com/StrongeGurke) |
| Approvers | [StrongeGurke](https://github.com/StrongeGurke) |

Changes by anyone else are reviewed before they are merged. Every signing request is approved by hand.

## Privacy

FrameLite collects nothing. It contacts GitHub to look for updates, which can be turned off in the settings,
and the sites used on the Workshop and Discover pages while you use them. See
[Updates](../README.md#updates) and [Use](../README.md#use).

## What gets signed

Only `frame-lite-setup.exe`, which is the program itself, built from this repository by
[release.yml](../.github/workflows/release.yml) on GitHub-hosted runners. Steam's `steam_api64.dll` and the
downloaded tools yt-dlp and Deno are not part of the project and are never signed or shipped by it.

## Turning it on (maintainer)

1. Turn on two-factor authentication for GitHub and SignPath.
2. Apply at <https://signpath.org/>. Read <https://signpath.org/terms.html> first. It expects a certain public
   reputation from executable programs, so a young project may be turned down.
3. After approval, in SignPath: create the project `FrameLite`, link GitHub as trusted build system with origin
   verification, add the artifact configuration `setup` from
   [`.signpath/artifact-configurations`](../.signpath/artifact-configurations), and the signing policies
   `test-signing` and `release-signing` (manual approval).
4. Install the SignPath GitHub App for this repository if SignPath asks for it.
5. In the repository: create the environment `release`, restrict it to the tag pattern `v*` and the branch
   `main`, add the secret `SIGNPATH_API_TOKEN` there, and add the repository variable
   `SIGNPATH_ORGANIZATION_ID`. If SignPath gave the project another slug, set `SIGNPATH_PROJECT_SLUG`.
6. Try it: **Actions → Release → Run workflow** on `main` uses the test policy.
7. Then change the status above and the note about signing in the README.
