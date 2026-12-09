/* Incremental save that keeps the save base (TL.0, OPEN-QUESTIONS TL0-1, AUDIT D8).
 *
 * A plain incremental save (pdf_save_document with do_incremental) moves the open document's save base
 * to the xref it just wrote (pdf-write.c:1265-1268, :1418-1420), so a second save from the same open
 * document chains to a table that is not in the new file: that file opens only by repair.
 * pdf_save_snapshot (mupdf/pdf/document.h:818) writes the same incremental file with MuPDF's own
 * snapshot options and leaves the document in memory "(essentially) unchanged": every save of a session
 * is the original's bytes + one tail that starts at the original's length and chains to its own xref.
 *
 * The target must be an empty (or new) file: an incremental save copies the original into it first.
 * Errors are caught with fz_try (a MuPDF throw must never unwind through Rust frames); the error text
 * may hold a path, so it is dropped (fz_ignore_error) and only a code is returned.
 *
 * Compiled by engine/build.rs against the headers of mupdf-sys 0.8.0 (MuPDF 1.27.2).
 */

#include "mupdf/fitz.h"
#include "mupdf/pdf.h"

/* 0 = saved; 1 = not a PDF; 2 = the file was repaired on open (no incremental save possible);
 * 3 = MuPDF error while writing. */
int gl_pdf_save_snapshot(fz_context *ctx, fz_document *fzdoc, const char *path)
{
	pdf_document *doc = pdf_specifics(ctx, fzdoc);
	if (!doc)
		return 1;
	if (!pdf_can_be_saved_incrementally(ctx, doc))
		return 2;
	/* TL.4b (D10): the writer loads every object of the file into the xref cache and MuPDF keeps them
	 * until the document is closed (530 MB on a 1.41 M-object file). The mark keeps everything in memory
	 * now - all of the session's changes, whose pending appearances the caller has finished before this
	 * call - and the clear drops only what was loaded after the mark and is unchanged and unheld: what
	 * the writer loaded. Nothing else runs between the two (one engine thread, one request). The clear
	 * also runs when the save throws. */
	pdf_mark_xref(ctx, doc);
	fz_try(ctx)
		pdf_save_snapshot(ctx, doc, path);
	fz_always(ctx)
		pdf_clear_xref_to_mark(ctx, doc);
	fz_catch(ctx)
	{
		fz_ignore_error(ctx);
		return 3;
	}
	return 0;
}
