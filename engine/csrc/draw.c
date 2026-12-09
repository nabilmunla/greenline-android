/*
 * 0.1.14 fix: draw a display list or a page into a pixmap with the draw device closed INSIDE a
 * MuPDF try.
 *
 * The mupdf crate (0.8.0) closes a device in `Drop`, with no try around it. When a draw is stopped
 * part way (cookie abort) while a clip or group is open, MuPDF's draw device still has it on its
 * stack and closing it throws "items left on stack in draw device". With no try frame MuPDF calls
 * exit(1): the app just closed (phone, 0.1.13 diagnostic build). Here the throw is caught and
 * returned as an error code; the device is always dropped.
 *
 * Exactly what the crate did before: fz_new_draw_device(ctx, fz_identity, pix) (the crate's
 * from_pixmap with an infinite clip), then fz_run_display_list or fz_run_page with the cookie.
 *
 * TL.2 (baked and live annotations): a page can be run with some annotations left out (`nums`, the
 * live ones: they are drawn in the layer instead), or with only those annotations (the layer). With
 * an empty list the page is run with fz_run_page exactly as before, so nothing changes when nothing
 * is live. Leaving annotations out mirrors fz_run_page: contents, then the annotations in page order
 * (pdf_run_page_annots: abort check, progress, pdf_run_annot), then widgets.
 */
#include "mupdf/fitz.h"
#include "mupdf/pdf.h"
#include <string.h>

static int listed(fz_context *ctx, pdf_annot *annot, const int *nums, int n)
{
	int num = pdf_to_num(ctx, pdf_annot_obj(ctx, annot));
	int i;
	for (i = 0; i < n; i++)
		if (nums[i] == num)
			return 1;
	return 0;
}

/* Run the annotations of `page` that are (`only`) or are not (!`only`) in `nums`. */
static void run_annots(fz_context *ctx, fz_page *page, fz_device *dev, fz_matrix ctm, fz_cookie *cookie,
	const int *nums, int n, int only)
{
	pdf_page *pp = pdf_page_from_fz_page(ctx, page);
	pdf_annot *annot;
	if (!pp)
		return;
	for (annot = pdf_first_annot(ctx, pp); annot; annot = pdf_next_annot(ctx, annot))
	{
		if (listed(ctx, annot, nums, n) != only)
			continue;
		if (cookie)
		{
			if (cookie->abort)
				break;
			cookie->progress++;
		}
		pdf_run_annot(ctx, annot, dev, ctm, cookie);
	}
}

/* mode 0: the page (fz_run_page when n == 0, else without the listed annotations);
 * mode 1: only the listed annotations (the layer). */
static void run_page(fz_context *ctx, fz_page *page, fz_device *dev, fz_matrix ctm, fz_cookie *cookie,
	const int *nums, int n, int mode)
{
	if (mode == 1)
	{
		run_annots(ctx, page, dev, ctm, cookie, nums, n, 1);
		return;
	}
	if (n == 0)
	{
		fz_run_page(ctx, page, dev, ctm, cookie);
		return;
	}
	fz_run_page_contents(ctx, page, dev, ctm, cookie);
	run_annots(ctx, page, dev, ctm, cookie, nums, n, 0);
	fz_run_page_widgets(ctx, page, dev, ctm, cookie);
}

static int caught(fz_context *ctx, char *msg, size_t msg_len)
{
	int code = 0;
	/* fz_convert_error also marks the error as handled (no "UNHANDLED EXCEPTION" at the next throw). */
	const char *m = fz_convert_error(ctx, &code);
	if (code == 0)
		code = FZ_ERROR_GENERIC;
	if (msg && msg_len)
	{
		strncpy(msg, m ? m : "", msg_len - 1);
		msg[msg_len - 1] = 0;
	}
	return code;
}

int gl_draw(fz_context *ctx, fz_display_list *list, fz_page *page, fz_pixmap *pix,
	fz_matrix ctm, fz_rect area, fz_cookie *cookie, const int *nums, int n, int mode, char *msg, size_t msg_len)
{
	fz_device *dev = NULL;
	int code = 0;
	fz_var(dev);

	if (msg && msg_len)
		msg[0] = 0;
	fz_try(ctx)
	{
		dev = fz_new_draw_device(ctx, fz_identity, pix);
		if (list)
			fz_run_display_list(ctx, list, dev, ctm, area, cookie);
		else
			run_page(ctx, page, dev, ctm, cookie, nums, n, mode);
		fz_close_device(ctx, dev);
	}
	fz_always(ctx)
		fz_drop_device(ctx, dev);
	fz_catch(ctx)
		code = caught(ctx, msg, msg_len);
	return code;
}

/* Record `page` without the listed annotations into `list` (TL.2: a page read while some of its
 * annotations are live). The list device is closed inside the try. */
int gl_record_page(fz_context *ctx, fz_display_list *list, fz_page *page, fz_cookie *cookie,
	const int *nums, int n, char *msg, size_t msg_len)
{
	fz_device *dev = NULL;
	int code = 0;
	fz_var(dev);

	if (msg && msg_len)
		msg[0] = 0;
	fz_try(ctx)
	{
		dev = fz_new_list_device(ctx, list);
		run_page(ctx, page, dev, fz_identity, cookie, nums, n, 0);
		fz_close_device(ctx, dev);
	}
	fz_always(ctx)
		fz_drop_device(ctx, dev);
	fz_catch(ctx)
		code = caught(ctx, msg, msg_len);
	return code;
}
