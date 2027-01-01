/* What the mupdf crate lacks for annotations (TL.1, AUDIT D2). Errors are caught here with fz_try (a
 * MuPDF throw must never unwind through Rust frames) and reported as codes, never as text.
 *
 * Compiled by engine/build.rs against the headers of mupdf-sys 0.8.0 (MuPDF 1.27.2).
 */

#include "mupdf/fitz.h"
#include "mupdf/pdf.h"

/* TL.5, a measurement's label (the desktop's labelAppearance, engine/src/mappear.rs): wrap the
 * annotation's /AP /N in a new form XObject whose content is `ops` (it draws the old form as /X0, the
 * line ends, the white box and the number in Helvetica-Bold /FL), with the given /BBox; then set /AP
 * and /Rect, and mark the annotation object clean so MuPDF's next update keeps this appearance.
 * 0 = done, 1 = no appearance stream (nothing done), 2 = MuPDF error. */
int gl_pdf_label_ap(fz_context *ctx, pdf_obj *annot, const unsigned char *ops, size_t len, const float *bbox, float opacity)
{
	pdf_document *doc = pdf_get_bound_document(ctx, annot);
	pdf_obj *ap, *res = NULL, *wrapd = NULL, *wrap = NULL, *apd = NULL, *t = NULL;
	fz_buffer *buf = NULL;
	fz_rect nb = fz_make_rect(bbox[0], bbox[1], bbox[2], bbox[3]);
	int code = 0;
	if (!doc)
		return 2;
	ap = pdf_dict_getp(ctx, annot, "AP/N");
	if (!pdf_is_stream(ctx, ap))
		return 1;
	fz_var(res);
	fz_var(wrapd);
	fz_var(wrap);
	fz_var(apd);
	fz_var(t);
	fz_var(buf);
	fz_try(ctx)
	{
		res = pdf_new_dict(ctx, doc, 3);
		t = pdf_dict_put_dict(ctx, res, PDF_NAME(XObject), 1);
		pdf_dict_puts(ctx, t, "X0", ap);
		t = pdf_dict_put_dict(ctx, res, PDF_NAME(Font), 1);
		t = pdf_dict_puts_dict(ctx, t, "FL", 4);
		pdf_dict_put(ctx, t, PDF_NAME(Type), PDF_NAME(Font));
		pdf_dict_put(ctx, t, PDF_NAME(Subtype), PDF_NAME(Type1));
		pdf_dict_put_name(ctx, t, PDF_NAME(BaseFont), "Helvetica-Bold");
		pdf_dict_put(ctx, t, PDF_NAME(Encoding), PDF_NAME(WinAnsiEncoding));
		t = pdf_dict_put_dict(ctx, res, PDF_NAME(ExtGState), 2);
		{
			pdf_obj *g = pdf_dict_puts_dict(ctx, t, "GSb", 2);
			pdf_dict_put(ctx, g, PDF_NAME(Type), PDF_NAME(ExtGState));
			pdf_dict_put_real(ctx, g, PDF_NAME(ca), 0.85);
			g = pdf_dict_puts_dict(ctx, t, "GSo", 3);
			pdf_dict_put(ctx, g, PDF_NAME(Type), PDF_NAME(ExtGState));
			pdf_dict_put_real(ctx, g, PDF_NAME(CA), opacity);
			pdf_dict_put_real(ctx, g, PDF_NAME(ca), opacity);
		}
		t = NULL;
		buf = fz_new_buffer_from_copied_data(ctx, ops, len);
		wrap = pdf_new_xobject(ctx, doc, nb, fz_identity, res, buf);
		apd = pdf_new_dict(ctx, doc, 1);
		pdf_dict_put(ctx, apd, PDF_NAME(N), wrap);
		pdf_dict_put(ctx, annot, PDF_NAME(AP), apd);
		pdf_dict_put_rect(ctx, annot, PDF_NAME(Rect), nb);
		pdf_clean_obj(ctx, annot);
	}
	fz_always(ctx)
	{
		fz_drop_buffer(ctx, buf);
		pdf_drop_obj(ctx, apd);
		pdf_drop_obj(ctx, wrap);
		pdf_drop_obj(ctx, res);
	}
	fz_catch(ctx)
	{
		fz_ignore_error(ctx);
		code = 2;
	}
	return code;
}

/* 1 if `doc` is a PDF whose permissions allow adding and changing annotations, else 0. PW.1: also 0 for an
 * encrypted file whose strings and streams use different methods: MuPDF writes new streams with the string
 * method, so a saved markup would not read back. */
int gl_pdf_can_annotate(fz_context *ctx, fz_document *doc)
{
	int ok = 0;
	pdf_document *pdf = pdf_specifics(ctx, doc);
	if (!pdf)
		return 0;
	fz_try(ctx)
	{
		ok = fz_has_permission(ctx, doc, FZ_PERMISSION_ANNOTATE);
		if (ok && pdf->crypt && strcmp(pdf_crypt_string_method(ctx, pdf->crypt), pdf_crypt_stream_method(ctx, pdf->crypt)))
			ok = 0;
	}
	fz_catch(ctx)
	{
		fz_ignore_error(ctx);
		ok = 0;
	}
	return ok;
}
