# Media limits

Every byte cap jinn puts on an attachment, beside the inline limit each
routed provider publishes for the same kind, and the reason jinn's is where
it is. The constants live in two places: `jinn_llm_support::media` for the
clip caps every path shares, and `jinn_webui2::attachment` for the image
cap the web UI's socket path applies.

A cap is a size, never a duration. A recording is as long as the user made
it, and only its bytes are what a provider or a frame would have to carry.
jinn enforces no duration limit anywhere.

## jinn's caps

| Kind | Cap | Where enforced | Why this number |
| --- | --- | --- | --- |
| Image | 5 MB | the web UI, at ingest (`MAX_IMAGE_BYTES`) | A pasted screenshot or a phone photo is well under it after sniffing; a larger one is one the user meant to shrink, and the sentence says so. |
| Video | 50 MB | browser at stop, server at upload, terminal at `@path` (`MAX_VIDEO_BYTES`) | The size of a few minutes of phone video, and under every routed provider's inline limit with margin. |
| Audio | 20 MB | browser at stop, server at upload, terminal at `@path` (`MAX_AUDIO_BYTES`) | Under OpenAI's inline audio limit, so a refused clip is one no routed provider would have taken. |

The clip caps are checked twice on purpose: the browser refuses before an
upload starts, so a 60 MB clip never crosses the link to be refused at the
far end; the server refuses again, because a page is not trusted and the
terminal's `@path` has no browser in front of it. Both refusals carry the
same sentence: the size, the cap, and the way out.

## Provider inline limits

What a provider accepts when media rides inside the request body, as
opposed to being uploaded ahead of time through a Files API. jinn sends
every attachment inline — there is no upload step on the provider side —
so these are the numbers a clip meets.

| Provider | Wire | Image | Video | Audio | Whole request |
| --- | --- | --- | --- | --- | --- |
| OpenAI Responses | `openai_responses` | 20 MB per `image_url` (data URL) | `input_video` with a data URL | 50 MiB per inline data URL, 64 MiB decoded across the request | 512 MiB combined inline image and audio |
| OpenAI Chat Completions, and routers speaking it | `openai_compat` | 20 MB per data URL | `video_url` as a data URL; the router forwards it | `input_audio` as base64; the router forwards it | the router's body limit |
| Google Gemini | via a router | part of the request payload | part of the request payload | part of the request payload | 100 MB per request for inline data (50 MB of it PDFs) |
| Anthropic | via a router | 10 MB base64 per image; 5 MB on Bedrock and Vertex | not an input modality | not an input modality | 32 MB |

Where a cell reads "the router forwards it", the limit is the upstream
provider's: OpenRouter and routers like it take the content part and pass
its bytes to whichever model serves the request, so a clip meets the
model's own limit at the far end. jinn's caps are set so that a clip under
them is under every one of these.

## Why 50 MB and 20 MB

A clip is persisted before anything downstream refuses it: the upload
route writes the bytes into `entry_blobs` as part of the send, and a
provider's refusal arrives turns later. A cap larger than the smallest
routed provider's inline limit would let a user record a clip that is
stored, sent, and then refused by the model with no way to shrink it from
the transcript. So the caps sit under the smallest inline limit of the
providers jinn routes to, with margin for base64's third again:

- Video at 50 MB is under Gemini's 100 MB request and OpenAI's 50 MB file
  form, and a 50 MB clip base64-encodes to about 67 MB, still under the
  100 MB request.
- Audio at 20 MB is well under OpenAI's 50 MiB inline audio, and encodes
  to about 27 MB.

## What a refusal looks like

In the web UI, a clip over its cap never leaves the composer: the sentence
appears under the chips, the chip is not added, and nothing is uploaded.
In the terminal, `@path` to a clip over its cap is a hard error naming the
file, its size, and the cap, and the message is not sent. In both, the
transcript never holds a partial clip, and `entry_blobs` holds nothing for
a clip that was refused.
