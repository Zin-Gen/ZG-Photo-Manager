ZG Photo Manager 0.9.4
======================

A fast picture viewer for Windows. Free software (GPL v3), no telemetry, no network access.
All picture decoders and the color management are own code.

Formats: JPEG, PNG + APNG, BMP, GIF, TIFF, WebP (also animated), AVIF (still
pictures), TGA, DDS (BC1-BC5, BC7, uncompressed, mipmaps), PSD/PSB (merged picture, else preview), Affinity .afphoto/.afdesign/.af
(embedded preview). The format is recognized by the contents, not by the extension: an AVIF
named .jpg opens too. Embedded ICC profiles are converted to sRGB (Options > General).
Pictures over 600 megapixels are shown reduced (TIFF and PNG at 1/2, 1/3 ..., JPEG at 1/8); the Info
panel shows the real size.

Four modes: View (one picture), Manage (folder tree + folder contents), Batch (renaming and
converting many files) and Duplicates (finding copies of pictures); switch with the View / Manage /
Batch / Duplicates buttons, Tab (View <-> the mode the picture was opened from), Ctrl+B (Batch) or
Ctrl+D (Duplicates). Opening a folder (command line, drag and drop) starts in Manage.
Settings are stored in zgphotomanager.ini, thumbnails in the folder "Thumbnails" next to the exe
(size limit and Manage cache... in Options > General: remove the thumbnails of a folder, of
pictures that no longer exist, or all; drives that are not connected are kept).
Each thumbnail stores the path of its picture; thumbnails stay after a picture is deleted or a drive is
disconnected (also removable and encrypted drives) until removed in Manage cache... or Options.
Thumbnails of version 0.3.0 (folder "thumbs") are not used any more and can be deleted.
The Info panel shows the file, size, color profile and EXIF at once, read from the file's headers
(on local disks only the needed parts are read); the rest follows when the picture is decoded.
Preload keeps the neighbouring pictures ready: the next one always, the previous one and the one after
next only while all of them together stay under 150 megapixels (less memory on notebooks).
The folder shown in Manage is watched by Windows: files that appear, disappear or change show up by
themselves (nothing is polled). Shortcuts (.lnk) can be opened, dropped or given on the command line.
No network access: the program has no network functions at all.

Keys
  Right, Down, PgDn, Space, wheel down   next picture
  Left, Up, PgUp, Backspace, wheel up    previous picture
  Home / End                             first / last picture
  Ctrl + wheel, + / -                    zoom (around the mouse pointer)
  1 / 0                                  actual size / fit to window (also enlarges small pictures)
  drag                                   move a zoomed picture
  R / L                                  rotate right / left (view only)
  F, F11, Enter, double-click            fullscreen
  Delete                                 move to Recycle Bin
  Shift+Delete                           delete permanently (asks first)
  I                                      Info panel
  M                                      show DDS mipmaps
  P, comma / period                      play / pause animation, previous / next frame
                                         (also the three buttons in the top bar)
  Ctrl+C / Ctrl+Shift+C / Ctrl+E         copy picture / copy path / open in File Manager
  Tab                                    View <-> Manage (or Batch / Duplicates)
  Ctrl+O, F10, Esc                       open, Options, close (Esc leaves fullscreen first)

Manage
  click, Ctrl+click, Shift+click, Ctrl+A select
  Ctrl+Shift+click                       add a range
  drag on empty space                    select with a rectangle (Ctrl: add)
  Ctrl+arrows, Ctrl+Space                move the cursor only, add / remove the item at the cursor
  Ctrl+I, Esc, click on empty space      invert the selection, select nothing
  arrows, PgUp/PgDn, Home/End            move the selection (Shift: extend it)
  Enter, double-click                    open picture / folder
  Backspace                              up one folder
  view icons in the top bar              Thumbnails, Details, Tiles, Filmstrip
  slider in the status bar               size of thumbnails / pictures / icons
  Ctrl + wheel, + / -                    the same size
  wheel                                  one row (Details: three rows, Filmstrip: one picture)
  click a Details column header          sort (again: reverse); drag its edge: width
  Ctrl+C / Ctrl+Shift+C / Ctrl+E         copy files / copy paths / open in File Manager
  Delete, Shift+Delete, F5               move to Recycle Bin, delete permanently, refresh
  shortcuts (.lnk) to folders            shown as folders with an arrow, open the folder;
                                         Up from there goes back to the shortcut
  right click                            menu (on a folder in the tree: Clear thumbnails)

Batch
  left: the folder tree and the open folder (Details); right: the queue and its settings
  into the queue                         drag files or folders (from the folder, the tree, the Explorer),
                                         double-click (Subfolders: folders with their subfolders)
  Enter, Open in the folder's menu       opens the picture in View
  in the queue                           drag a row by its name to reorder, drag from elsewhere to
                                         select with a rectangle (Ctrl: add), drag a column edge: width;
                                         Delete or the right-click menu removes from the queue (no files
                                         are deleted), Clear queue; Ctrl+A, arrows
  Rename                                 steps: template (* = name, ### = number, {date} {time} {w} {h}
                                         {camera} {folder} {ext}), search and replace, case, insert,
                                         remove, spaces; the new names show at once, conflicts in orange;
                                         rename the originals, or copy them under the new names into
                                         a folder (existing files: ask, skip, add a number, overwrite);
                                         Undo / Ctrl+Z (copies go to the Recycle Bin)
  Convert                                JPG, PNG, GIF, BMP, TGA, DDS, each with its own size (W, H, keep
                                         proportions, only shrink) and settings ("..."): JPG quality,
                                         colour sampling 4:2:0 / 4:4:4, optimized Huffman tables, matte;
                                         PNG compression; GIF palette (automatic, black & white,
                                         grayscale, web colours), 2-256 colours, dithering (Floyd-
                                         Steinberg, ordered), matte; TGA RLE, top-down / bottom-up;
                                         DDS Auto (BC1, or BC3 with transparency), BC1, BC3, BC7,
                                         uncompressed, mipmaps; resampling nearest neighbour / bilinear /
                                         bicubic / Lanczos;
                                         operations (sRGB, strip metadata, rotate by EXIF, rotate, flip,
                                         grayscale) in their order; output folder ("..." chooses it),
                                         subfolder, file name, what to do with existing files; parallel
                                         processing
                                         an output that cannot keep the EXIF orientation (GIF, BMP, TGA,
                                         DDS, or metadata stripped) gets its pixels turned instead;
                                         formats without colour profiles get sRGB colours
  big pictures                           converted at full size (also over 600 megapixels); TIFF, PNG,
                                         JPEG (baseline) and PSD are read and written in bands, so they
                                         need little memory; other formats when they fit in the free
                                         memory, one at a time; else "not enough memory"
  The queue and the batch settings are not saved.

Duplicates
  Scan                                   the folder tree, the folders to search, the pictures found and
                                         the settings; folders are added by dragging (from the tree, the
                                         folder, the Explorer) or by a double-click in the tree;
                                         Delete or the right-click menu removes them (Subfolders: with
                                         their subfolders)
  pictures found                         search, sort by a column, drag a column edge: width; a dot:
                                         the picture has copies; double-click / Enter opens it in View
  settings                               Sensitivity, Aspect tolerance (changing them only groups the
                                         pictures again), graphics card (OpenCL; JPEG is decoded on it,
                                         checked against the processor, falls back by itself),
                                         parallel pictures; Scan analyses again only changed files
  order of the copies                    fixed rules plus a fixed model learned from choices made in
                                         Pixel Sorter AI: resolution, real detail (enlarged copies),
                                         JPEG / WebP quality, smoothing, sharpening, overlays
                                         (watermarks, text); the program does not learn
  Matches                                the groups, best copy first (BEST), with score and notes;
                                         check copies (box, Space, "Check copies" of a group, Check all
                                         copies), Clear checks, Move checked..., Delete checked (to the
                                         Recycle Bin, asks first); double-click / Enter: Compare
  Compare                                Side by side, Flip (F, click), Difference; both copies drawn at
                                         the same size; wheel: zoom, drag: move (both together), Fit,
                                         100 % (of the larger copy), double-click switches them;
                                         the strip of the group: left click A, right click B;
                                         Left / Right: next B, PgUp / PgDn: group, Space: check B,
                                         Delete: delete B; Not a copy: B is no longer shown with this
                                         group (until the program closes)
  The folders, the results and the ignored pictures are not saved.

Moving and copying (Manage and Batch)
  drag files or folders onto a folder    on the same drive they are moved, to another drive copied;
  (in the tree or the folder)            Shift always moves, Ctrl always copies; the label at the
                                         pointer says what will happen
  existing files                         Replace (the old ones go to the Recycle Bin), Skip, Keep both
                                         (on a drive without a Recycle Bin Replace deletes the old ones for
                                         good, the question says so); a copy into the same folder gets a number
  Ctrl+Z                                 undoes the last move / copy (copies go to the Recycle Bin)

Building from source (Rust)
  cargo build --release --target x86_64-pc-windows-gnu
