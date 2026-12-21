---
handoff_id: ho_0061_2026_05_21
date: 2026-05-21
title: FAQ
project: APMultitool
status: v1.0.2
tags:
  - faq
  - portal
  - v1.0.2
  - docs
---

# AP Multitool v1.0.2, Frequently Asked Questions

This FAQ covers setup, downloads, and bug reports for AP Multitool v1.0.2. Author: Alan Woodyard.

## 1. What is APMultitool?
APMultitool is a secure, 100% offline local document suite engineered specifically for legal support professionals. It runs directly on your computer to compile court-ready document packets, harvest email attachments, and apply permanent, flattened Bates stamping without uploading any sensitive client files to third-party cloud servers. The Load File Workbench validates and writes Concordance .DAT and Opticon .OPT files on this computer.

## 2. Who should use this beta?
This early-access Windows beta is designed for trusted legal assistants, freelance paralegals, and early adopters who are comfortable evaluating pre-release software and providing constructive feedback to improve the platform before the final general-audience release.

## 3. Which systems can I download?
v1.0.2 publishes a Windows exe for 64-bit Windows 10 and 11, and a macOS disk image for Apple Silicon and Intel. Linux is not linked from this FAQ.

## 4. Is this software production-ready?
While fully functional and robust, this is an early beta release. We highly recommend keeping backups of your source documents and double-checking compiled files (such as final exhibit numbering or file sizes) before official court submission.

## 5. Why might Windows SmartScreen warn me?
Because APMultitool is a newly compiled release and not yet signed with a commercial certificate, Windows Defender will display a warning dialog (*"Windows protected your PC"*) when running the installer. This is completely normal. To proceed:
1. Click **"More info"** inside the blue warning dialog.
2. Click **"Run anyway"** to launch the installation wizard.

As more beta users run the software, the warning will disappear once the application gains reputation.

## 6. Do I need Microsoft Office installed?
Yes, locally compiling or converting Microsoft Word (.docx) and Excel (.xlsx) files requires a local installation of Microsoft Office on the same machine. This allows the application to utilize Office's local rendering engine to ensure perfect visual fidelity. Note that standard PDF merging, image handling, and text file operations do not require Office.

## 7. What is the Load File Workbench?
The Load File Workbench reads and writes Concordance .DAT and Opticon .OPT load files on this computer. Validation, conversion, and emit stay offline. Document files and load files are not uploaded.

## 8. Where do I download v1.0.2?
The Windows exe and the macOS disk image are the v1.0.2 files on download.accessparalegalservices.com.

Windows: [ap-multitool-v1.0.2-windows-x64.exe](https://download.accessparalegalservices.com/ap-multitool/windows/ap-multitool-v1.0.2-windows-x64.exe)

macOS: [APMultitool_Setup_v1.0.2.dmg](https://download.accessparalegalservices.com/ap-multitool/macos/APMultitool_Setup_v1.0.2.dmg)

## 9. Do these download links change between releases?
These URLs name the v1.0.2 files. Windows is `https://download.accessparalegalservices.com/ap-multitool/windows/ap-multitool-v1.0.2-windows-x64.exe`. macOS is `https://download.accessparalegalservices.com/ap-multitool/macos/APMultitool_Setup_v1.0.2.dmg`. A later release uses a new file name. Check the SHA-256 sidecar before you run a file.

## 10. Where do I send bug reports and feedback?
Please send all bug reports, technical logs, feature requests, and general usage feedback via email to:
[info@accessparalegalservices.com](mailto:info@accessparalegalservices.com)

## 11. What information should I include in a bug report?
To help our team troubleshoot and deploy fixes quickly, please try to include the following in your email:
- **Action Steps:** A brief description of what you were trying to do and what happened instead.
- **Environment Details:** Which version of Windows you are running.
- **Visuals:** A screenshot of any error dialogs or UI layout issues (if applicable).
- **Support Bundle:** A copy of the offline Support Bundle (ZIP).

*How to Export a Support Bundle:* Open the **Help & About** view inside APMultitool and click **"Export Support Bundle"**. This generates a ZIP file on your desktop containing only logs and environment configurations. No document contents or confidential client details are ever collected.

Author: Alan Woodyard. Copyright 2026 Alan Woodyard.
