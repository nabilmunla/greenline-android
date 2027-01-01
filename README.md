# Greenline for Android

A PDF viewer for large drawings on Android phones, with measuring and markup. It is the phone companion to the [Greenline PDF Editor](https://github.com/nabilmunla/greenline-pdf-editor) desktop app.

Greenline is built for big, dense sheets: architectural, structural and MEP drawings with very dense line work.

## Features
- **Opens large PDFs** through Android's file picker, "Open with" and Share. MuPDF reads each file in pieces; the whole file is never copied into memory.
- **Open with Greenline:** Greenline appears in Android's "Open with" and Share menus for PDFs. You can make it your default PDF app.
- **Touch viewing:**
  - pinch to zoom, from the whole sheet up to 1600 %;
  - drag to pan;
  - swipe up or down to change pages (Settings > Page direction switches to sideways);
  - double-tap to zoom in or back out.
- **Sharp when you stop:** when you stop moving, the visible area is redrawn at your screen's own resolution. Very heavy sheets that exceed the memory limit sharpen only up to 400 %.
- **Start screen:**
  - recent files with thumbnails;
  - a "Continue" card that reopens the last file at the page you were on.

  Files opened from attachments usually can't be reopened later, so they don't appear in Recent.
- **Memory:** the app's memory limits follow your phone's RAM, and it releases memory when Android asks.
- **Updates:** once a day the app checks this repository for a newer release and offers it on the start screen. One tap downloads it; Android then asks you to install. The download is checked first: it must be this app, a newer version, and signed with the same key. Settings > Updates turns the daily check off.
- **Measure:** set a sheet's scale from a list or calibrate it on a known dimension, then measure lengths, runs of several segments, perimeters and areas. Metric, or feet and inches with an imperial scale.
- **Mark up and comment:** pen, line, arrow, rectangle, cloud, text box and note pins, with a list of the comments, measurements and other markups in the file. Choose Select, then tap a markup to move it, change its colour or delete it; undo and redo.
- **Password-protected PDFs:** the app asks for the password each time you open the file and does not store it. You can mark up and save a locked file; it stays locked with the same password. Recent keeps no picture of it.
- **Save and share:** "Save a copy" (the default) puts a marked copy in Downloads/Greenline and leaves the original as it was; "Save into the original" adds the markups to the file itself. When a file cannot be saved into safely, the app saves a copy instead and says why. Share sends the file that holds your markups: the marked copy, or the open file itself when it has no markups or they were saved into it. Unsaved markups are saved first. Markups are standard PDF annotations: the Greenline PDF Editor on the PC shows the same measurements, and other PDF apps show the markups.
- **Unsaved work is kept:** markups not yet saved are kept on the phone. If the app is closed or stops, they come back the next time you open the same file.

Search is planned.

## Install
1. Download the APK from [Releases](../../releases) and open it on your phone.
2. Android asks you to allow installs from that source. Allow it, then tap Install.

Updates are signed with the same key and install over the previous version. From 0.1.9 on, the app offers new versions itself; you can also use the Releases page or an updater such as Obtainium.

Requirements: Android 11 or later, on a 64-bit ARM phone.

## Privacy
- Greenline has no account and no analytics.
- Its only network connection is the update check. About once a day while the app is open (and when you tap Check now) it asks GitHub for this repository's latest release. It downloads an update, from GitHub, only when you tap Update. The app sends nothing about you, your phone or your files; GitHub sees your internet address (IP), as any website does. You can turn the daily check off in Settings > Updates.
- Your files stay where they are. Greenline changes a file only when you choose "Save into the original"; otherwise it saves a marked copy in Downloads/Greenline.
- Markups you have not saved yet are kept in the app's own storage on your phone until you save them.
- The recent-files list, its thumbnails and your unsaved markups stay on your phone. They are excluded from backups and from device-to-device transfers, so save your markups before you move to a new phone.

## Building from source
**Tools:**
- Rust (stable) with the `aarch64-linux-android` target
- Android SDK with build-tools 35 or later
- NDK 27.2.12479018
- JDK 17
- `tauri-cli` 2

**Build:** `tools/build-apk.sh` builds, aligns and signs the APK. Two things to know before you run it:
- It refuses to run without a non-empty leak-check list at `~/.greenline-denylist`: one word or phrase per line that must never appear in a build.
- On its first run it creates a signing key in `~/.greenline-keys/`.

**Engine tests:** `cargo test --release -p greenline-engine`.

## Licence
- AGPL-3.0-or-later (see `LICENSE`).
- Greenline uses [MuPDF](https://mupdf.com) (AGPL) through the `mupdf` Rust crate, and [Tauri](https://tauri.app).
