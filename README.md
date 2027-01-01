

# iksplorer
<img src="assets/icon.png" alt="iksplorer logo" width="42">

iksplorer is a two-pane file manager for Linux. Browse folders and drives in the sidebar and manage your files in the main pane.

![iksplorer showing its folder sidebar, toolbar, and file list](assets/screenshot.png)

## Features

- Browse mounted drives and jump to Home, Downloads, and your favorite folders. System EFI mounts at `/boot/efi` and `/efi` are hidden from the sidebar.
- Save SMB hosts, browse their shared folders, and mount individual shares, optionally at startup.
- Open files with their default apps, copy or move files, and send items to the Trash.
- Create an empty file (**Ctrl+N**) or folder (**Ctrl+Shift+N**) from the toolbar or by right-clicking empty space in a local or mounted folder.
- Rename a file or folder from its context menu or by selecting it and pressing **F2**. The dialog selects the filename stem so you can keep the extension. This also works inside SMB shares. Use **Ctrl+click** to select a folder without opening it.
- Search for files and folders by name across the current folder and its subfolders.
- Create ZIP archives and extract ZIP and TAR archives, including compressed TAR files.
- See what takes up space with an interactive disk usage chart.
- View file details, edit permissions, and customize folder icons.
- Open a terminal in the current folder and use shortcuts for common actions.
- Choose a light or dark theme, or follow your system setting.
- Install for your user account, then use **Settings → Check for updates now** or enable daily checks.

## File transfers

The **File transfers** window opens for local copies and moves, and for SMB
copies. Copies between SMB folders go directly from one share to the other,
without a local copy. It shows the current item, the source and destination, and progress.
Speed and estimated time are shown when enough data is available. You can
close the window while transfers run and reopen it from the status bar.
Use **Cancel** on a running transfer to stop it. Finished files stay in place,
and an interrupted move keeps the source of the item it was still copying.

## SMB browsing

Click a saved SMB host to list its shares, then click a share or subfolder to
browse its contents directly in the right pane. Use **Back** or **Parent
folder** to go up. After you sign in, iksplorer keeps the host password in
memory until the app closes, so you can return to the host without signing
in again. Direct browsing uses the Samba client library
(`libsmbclient`). Double-click a file or choose **Open** from its context menu
to open a temporary read-only copy in your default app. If the download takes
more than a moment, it appears in **File transfers**, where you can cancel it.
Temporary copies are removed when iksplorer closes.

Use **Copy** and **Paste** to copy files and folders between local and SMB
folders, or between SMB folders. Paste is available from the background menu
and with **Ctrl+V**. **Delete…** moves the selected items into a
`.iksplorer-trash` folder in the current SMB directory after confirmation.
Later deletes in the same folder reuse it, and an item whose name is already
taken there gets a number, such as `report (2).pdf`. The share must allow the
corresponding writes and moves.

## Mounting SMB shares

To use a share as a local folder, right-click it in the host's list and choose
**Set up local mount…**, or use the **Add network share or host** toolbar
button. Enter a name, the SMB address, the username, and an empty local folder
to mount it at. Leave the username empty for guest access. **Create folder**
creates a missing mount folder.

Click a saved share in the sidebar to mount and open it. Mounting asks for
administrator approval each time. Select **Remember password** to keep the SMB
password in your desktop keyring. To mount without approval, or to mount at
startup, select **Mount at startup**, choose **Copy /etc/fstab entry**, and have
an administrator add that line with `sudoedit /etc/fstab`. Shares with such an
entry mount as your user, and startup mounts use the remembered password.
Right-click a share to unmount it, edit it, forget its password, or remove it.

## Requirements for SMB

Install these for the SMB features (package names vary by distribution):

- Samba client library (`libsmbclient`) to browse and copy files on shares.
- `smbclient` to list a host's shares and to rename items on a share.
- `cifs-utils` and a Polkit authentication agent to mount shares.
- `secret-tool` and a running desktop keyring, such as GNOME Keyring or KWallet,
  to remember passwords.
