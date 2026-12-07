---
layout: ../layouts/PolicyLayout.astro
title: Privacy Policy
description: What hosted GitNotify receives, what it keeps, and how to access or delete your information.
updated: "2026-12-08"
---

Borderless Technology Solutions (BTS) operates hosted GitNotify at api.gitnotify.app and the website at gitnotify.app. For privacy questions or requests, email [support@gitnotify.app](mailto:support@gitnotify.app).

This policy covers our hosted service and website. If you run GitNotify on your own Cloudflare account or self-host the Rust server, the operator of that installation is responsible for its data and privacy practices.

## GitHub activity

GitHub sends us signed webhooks about pull requests, reviews, workflow runs, jobs and changes to app installations or authorisations. These events can include activity by people who have never linked a GitNotify account.

We use the activity to make cards, track who owns an incident, deliver notifications and put together digests. We keep the information shown on cards, such as repository names, GitHub logins, titles, branches, review and run statuses, job names and timings, the failed step, and short first-line excerpts from reviews and commit messages. We also keep the IDs, timestamps and merge and incident records needed to match updates and assign owners. We do not store the full webhook payload, pull request descriptions, diffs or build logs.

## Discord, Slack and Telegram

- Discord sends us slash commands, menu selections, button presses and an installation notice. We have no Discord gateway connection or message content access. We use Discord's API to check the channels and permissions we set up and to post and edit our cards.
- Slack sends us commands, button presses and notices when the app is uninstalled or its bot token is revoked. The bot has no message-reading scopes or subscriptions. We can check a user's role and details of the private channels the bot can access.
- Telegram privacy mode is enabled. Telegram can still send ordinary messages, for example when the bot is a group admin or someone writes to it privately. We check incoming updates for commands, group upgrades, changes to the bot's membership and button presses. We drop unmatched updates without keeping or logging their message text.

We do not read chat history or use ordinary conversations. We keep chat space IDs and settings, along with Slack workspace names and Telegram group titles when available. Setup records include who installed the app or connected a repository. Routing records include repository, channel, topic and Discord role IDs. We keep the IDs of messages we post so we can edit them. People with access to the destination can see the cards and team digests posted there.

## Signing in and linking your account

When you sign in with GitHub, we use your numeric GitHub user ID and login. If you are connecting repositories, we also check which app installations you can see and which repositories on them you administer. The sign-in session keeps the account and repository details used to finish connecting. We request revocation of the GitHub sign-in token when we finish using it and do not keep it.

When you link yourself, we save your GitHub user ID and login, your Discord, Slack or Telegram user ID, the ID of the server, workspace or group where you linked, and your notification preference. This lets us match you to review and incident activity in that space. You can set notifications to mention, direct message or off.

To remove your link and personal digest in one space, confirm `/forget-me` in Discord, `/gitnotify forget-me` in Slack or `/forget_me` in Telegram. To remove your links across all spaces, revoke GitNotify in GitHub under **Settings → Applications → Authorized GitHub Apps**. We remove those links when we receive the revocation notice. This does not remove activity attributed to you on GitHub cards or erase the audit trail.

## Email digests

Personal email digests are optional. We store the schedule, time zone and delivery choice. There are two ways to send them.

- For spaces that BTS enables for the built-in sender, we look up the address by GitHub login in the Worker's secret configuration. Cloudflare Email Service receives the recipient address and email to deliver it. The address is not stored in the GitNotify database. Email us if you want us to update or remove a built-in address.
- When your team uses its own relay, we send the relay a signed request with the reader's GitHub login and, for a scheduled send, the digest. Your team sets the address in its relay and is responsible for it. GitNotify does not look up the recipient's address on this path.

## Security, logs and cookies

Discord webhook URLs, Slack bot tokens and email relay shared secrets are encrypted at rest with AES-GCM. We keep a relay's URL and delivery status so we can send to it.

Routine application logs record IDs and operational outcomes, such as whether a delivery was sent or dropped. They also include operational details such as event types, repository names and error descriptions. Cloudflare Workers records request and invocation details. A separate audit trail records when an administrative action happened, who acted and what it affected.

BTS also receives operational notices in a private Discord channel. When a GitHub account installs, suspends or removes the GitHub App, or a Discord server, Slack workspace or Telegram group adds or removes GitNotify, the notice shows the account login or the space's name, the member count for a Discord server, the id and the new total. A daily summary shows install and space totals, how many deliveries arrived and cards were sent, merges, incidents and the public repository's star, fork and download counts. These notices contain no GitHub activity such as titles, branches or messages, and nothing about the people in a space.

The public website does not set cookies or use advertising or tracking scripts. It can save your theme choice in your browser's local storage. The hosted API uses short-lived security cookies during sign-in and Slack installation to tie the process to your browser.

## How long we keep data

The hosted service runs its database cleanup daily. The following periods apply to its active database:

- Webhook delivery IDs and records used to prevent duplicate notifications or digests expire after 7 days.
- Pull request and run state, posted message IDs and resolved incidents expire 30 days after their last recorded update. Merge records expire 30 days after the merge. Open incidents stay until they are resolved.
- GitHub sign-in and Slack installation sessions expire after 10 minutes. Cleanup deletes those records once they are more than a day past expiry.
- Links, routes and digest settings stay while configured. There is no automatic age limit for core GitHub installation and repository records or audit records. Expired Discord setup records are kept until the server is purged. We clear old records used to recognise our own GitHub token revocations when we record a new one.
- After we mark a Discord server, Slack workspace or Telegram group as removed, its integration records become eligible for deletion after 30 days. A Telegram group marked public follows the same schedule.

Updates waiting for delivery are held in a Cloudflare queue, including the pull request and run titles the cards show. An update that keeps failing can stay in a holding queue for up to 4 days before it is discarded. Cloudflare Workers Logs can keep logs for up to 7 days. Deleted database records may remain in Cloudflare's recovery history for up to 30 days. Copies already delivered to your chat or inbox are subject to that platform's or mailbox operator's retention. If you email us, we use your address and what you send to respond. We keep correspondence as long as needed to handle your request and meet legal obligations.

## Removing an app or bot

Removing a repository from the GitHub App deletes its chat routes and connections when we receive the notice. When you uninstall the GitHub App, we mark the installation deleted and remove connections and routes for the repositories recorded for it. Shared GitHub records follow the retention rules above.

Remove GitNotify from a Discord server, Slack workspace or Telegram group to start removal of the chat integration. Discord removal is detected by a scheduled check. Slack clears the stored bot token when the removal or token revocation notice arrives. The daily cleanup removes the integration records after the 30-day window if the space is still marked removed or public. To remove messages already posted, delete them in the chat itself.

## Who processes data and where

Cloudflare hosts the service and stores its records. GitHub supplies activity and handles GitHub sign-in. Discord, Slack and Telegram send interactions to GitNotify and receive the cards, notifications and chat digests intended for them. Discord also receives the operational notices described above, in a private BTS channel. Cloudflare Email Service delivers built-in email, and a relay you choose receives the information needed to send your team's digests. Each platform also handles data under its own privacy policy.

Cloudflare runs on a global network. These providers may process information outside the country you live in, including in the United States. For transfers covered by EU or UK rules, we use a valid transfer mechanism where one is required. [Cloudflare's data processing addendum](https://www.cloudflare.com/cloudflare-customer-dpa/) describes its standard contractual clauses and the UK addendum for restricted transfers. Where the Australian Privacy Principles apply to overseas disclosures, we take the steps they require to protect your information. Email us for details about a transfer or a copy of the relevant safeguards.

We do not sell personal information.

## Legal bases and your rights

Where the EU or UK GDPR applies, we use personal data as needed to provide the features you request under our [Terms of Service](/terms/), including account linking and delivery. We rely on our legitimate interests to run and secure the service, prevent duplicate sends and show relevant GitHub activity, including contributions by people who have not linked. We balance those interests against your rights. We may also process data where the law requires it.

Under the EU or UK GDPR, you can ask to access, correct, delete or restrict the use of your personal data, or receive a portable copy where that right applies. You have the right to object to processing based on legitimate interests. You can also complain to your data protection authority, such as the [UK Information Commissioner's Office](https://ico.org.uk/make-a-complaint/) or your [national authority in the EU](https://www.edpb.europa.eu/about-edpb/our-members_en).

Under Australia's Privacy Act 1988 and the Australian Privacy Principles where they apply, you can request access or correction and complain about how we handle your information. You can also ask us to delete your information or object to its use. Email [support@gitnotify.app](mailto:support@gitnotify.app) with the details. We may ask for information to confirm your identity and will explain the outcome or any limits that apply. If you are unhappy with our response or have received none after 30 days, you can complain to the [Office of the Australian Information Commissioner (OAIC)](https://www.oaic.gov.au/privacy/privacy-complaints/lodge-a-privacy-complaint-with-us).

## Children

The hosted service is intended for people aged 13 or older who also meet the age requirements of the platforms they use. If you think we have information about a child who should not be using the service, email us so we can look into it and remove it where appropriate.

## Changes to this policy

We will post updates here and change the date at the top. If a change materially affects how we use personal information, we will give notice before it takes effect where required by law.
