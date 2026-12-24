#!/usr/bin/env python3
"""Writes ../words.blood and ../props.blood: every keyword and property name the engine knows, as
codes, with the tables that look them up. Add a word below and run this from anywhere."""
import pathlib, re

HERE = pathlib.Path(__file__).resolve().parent.parent

WORDS = """
initial inherit unset revert revert-layer
auto none normal hidden visible both left right top bottom center start end stretch baseline first last safe unsafe
block inline inline-block flow flow-root flex inline-flex grid inline-grid table inline-table contents list-item flow-root-list-item inline-list-item inline-block-list-item run-in ruby block-ruby ruby-text spaces math
table-row-group table-header-group table-footer-group table-row table-cell table-column table-column-group table-caption
-webkit-box -webkit-inline-box -webkit-flex -webkit-inline-flex
static relative absolute fixed sticky -webkit-sticky
clip scroll overlay collapse
row row-reverse column column-reverse nowrap wrap wrap-reverse balance pretty stable
flex-start flex-end flow-start flow-end self-start self-end space-between space-around space-evenly anchor-center legacy
min-content max-content fit-content -webkit-fit-content -webkit-max-content -webkit-min-content -webkit-fill-available -moz-available
content-box border-box padding-box margin-box fill-box stroke-box view-box half-border-box no-clip border-area text -webkit-text
subgrid masonry auto-fill auto-fit dense span
solid dashed dotted double groove ridge inset outset wavy
thin medium thick
repeat no-repeat repeat-x repeat-y space round
cover contain fill scale-down local
closest-side closest-corner farthest-side farthest-corner circle ellipse at from to in
shorter longer increasing decreasing hue
srgb srgb-linear display-p3 display-p3-linear a98-rgb prophoto-rgb rec2020 lab oklab xyz xyz-d50 xyz-d65 hsl hwb lch oklch
multiply screen overlay darken lighten color-dodge color-burn hard-light soft-light difference exclusion saturation color luminosity plus-lighter plus-darker
alpha luminance match-source add subtract intersect exclude source-over source-in source-out xor
isolate
italic oblique bold bolder lighter
xx-small x-small small large x-large xx-large xxx-large smaller larger
caption icon menu message-box small-caption status-bar
ultra-condensed extra-condensed condensed semi-condensed semi-expanded expanded extra-expanded ultra-expanded
horizontal-tb vertical-rl vertical-lr sideways-rl sideways-lr mixed upright sideways lr lr-tb rl rl-tb tb tb-rl digits
anchor anchor-size self-block self-inline span-left span-right span-top span-bottom span-all x-start x-end y-start y-end span-x-start span-x-end span-y-start span-y-end span-inline-start span-inline-end span-block-start span-block-end span-start span-end self-x-start self-x-end self-y-start self-y-end span-self-x-start span-self-x-end span-self-y-start span-self-y-end self-block-start self-block-end self-inline-start self-inline-end span-self-block-start span-self-block-end span-self-inline-start span-self-inline-end span-self-start span-self-end balance-all
serif sans-serif monospace cursive fantasy system-ui ui-serif ui-sans-serif ui-monospace ui-rounded emoji fangsong -apple-system blinkmacsystemfont
common-ligatures no-common-ligatures discretionary-ligatures no-discretionary-ligatures historical-ligatures no-historical-ligatures contextual no-contextual
small-caps all-small-caps petite-caps all-petite-caps unicase titling-caps
lining-nums oldstyle-nums proportional-nums tabular-nums diagonal-fractions stacked-fractions ordinal slashed-zero
jis78 jis83 jis90 jis04 simplified traditional full-width proportional-width historical-forms sub super stylistic styleset character-variant swash ornaments annotation
justify match-parent -webkit-center -webkit-left -webkit-right -webkit-match-parent
uppercase lowercase capitalize full-size-kana
pre pre-wrap pre-line break-spaces preserve preserve-breaks preserve-spaces
break-all keep-all break-word auto-phrase anywhere
text-top text-bottom middle
disc square decimal decimal-leading-zero lower-roman upper-roman lower-alpha upper-alpha lower-latin upper-latin lower-greek disclosure-open disclosure-closed inside outside
rtl ltr
underline overline line-through blink from-font skip-ink all
ease ease-in ease-out ease-in-out step-start step-end cubic-bezier steps running forwards backwards reverse system additive-symbols negative prefix suffix pad fallback cyclic numeric additive extends
pixelated crisp-edges -webkit-optimize-contrast optimizespeed optimizequality smooth high-quality
open-quote close-quote no-open-quote no-close-quote
currentcolor transparent light dark only
features-opentype features-aat color-colrv0 color-colrv1 color-sbix color-cbdt palettes
min-device-aspect-ratio max-device-aspect-ratio picker picker-icon checkmark
rules frame groups rows cols void above below hsides vsides lhs rhs absmiddle absbottom texttop -webkit-baseline-middle
url src var env attr if else sibling-index sibling-count counter counters symbols string type raw-string
linear-gradient radial-gradient conic-gradient repeating-linear-gradient repeating-radial-gradient repeating-conic-gradient
-webkit-linear-gradient -webkit-radial-gradient -webkit-repeating-linear-gradient -webkit-repeating-radial-gradient -webkit-gradient linear radial color-stop
image-set -webkit-image-set image cross-fade element
rgb rgba hsla color-mix light-dark contrast-color r g b h s l w c a x y z
calc min max clamp mod rem sin cos tan asin acos atan atan2 pow sqrt hypot log exp abs sign up down nearest to-zero e pi infinity -infinity nan calc-size progress size any -webkit-calc
px em ex ch cap ic lh rlh rex rch rcap ric vw vh vi vb vmin vmax svw svh svi svb svmin svmax lvw lvh lvi lvb lvmin lvmax dvw dvh dvi dvb dvmin dvmax cqw cqh cqi cqb cqmin cqmax
cm mm q in pt pc deg grad rad turn ms hz khz dpi dpcm dppx fr
matrix matrix3d translate translatex translatey translatez translate3d scalex scaley scalez scale3d scale rotate rotatex rotatey rotatez rotate3d skew skewx skewy perspective
blur brightness contrast drop-shadow grayscale hue-rotate invert opacity saturate sepia
rect xywh polygon path shape nonzero evenodd
minmax row-start fit-content
print speech
width height aspect-ratio device-width device-height device-aspect-ratio orientation portrait landscape resolution -webkit-device-pixel-ratio -webkit-min-device-pixel-ratio -webkit-max-device-pixel-ratio
prefers-color-scheme prefers-reduced-motion prefers-reduced-transparency prefers-contrast prefers-reduced-data no-preference reduce more less custom forced-colors active inverted-colors inverted
hover pointer any-hover any-pointer coarse fine color-index monochrome color-gamut dynamic-range video-dynamic-range high standard scripting enabled initial-only update fast slow overflow-block overflow-inline paged optional-paged display-mode fullscreen standalone minimal-ui browser p3 scan interlace progressive -webkit-transform-3d
min-width max-width min-height max-height min-aspect-ratio max-aspect-ratio min-resolution max-resolution min-color max-color min-device-width max-device-width min-device-height max-device-height min-color-index max-color-index min-monochrome max-monochrome
not and or layer supports selector font-tech font-format at-rule
media import container font-face property page keyframes -webkit-keyframes -moz-keyframes -o-keyframes counter-style charset namespace scope starting-style font-feature-values font-palette-values view-transition position-try
squircle scoop notch superellipse from-image preserve-3d flat vline hline line curve arc ccw cw move of by with large small margin-box origin close ray sides reverse
butt bevel miter miter-clip arcs context-fill context-stroke non-scaling-stroke linearrgb
markers stroke
use-script no-change reset-size central hanging mathematical ideographic alphabetic text-after-edge text-before-edge
root empty link any-link visited checked disabled read-only read-write required optional valid invalid placeholder-shown default indeterminate focus focus-within focus-visible target defined
is where has matches -webkit-any -moz-any nth-child nth-last-child nth-of-type nth-last-of-type first-child last-child only-child first-of-type last-of-type only-of-type lang dir host host-context open popover-open modal fullscreen autofill -webkit-autofill user-valid user-invalid in-range out-of-range playing paused target-within local-link past future current state picture-in-picture -webkit-full-screen seeking stalled buffering muted volume-locked
before after marker placeholder first-line first-letter selection backdrop -webkit-input-placeholder -webkit-file-upload-button palette-mix -webkit-calendar-picker-indicator -webkit-inner-spin-button -webkit-search-cancel-button -webkit-slider-runnable-track -webkit-slider-thumb -webkit-progress-bar -webkit-progress-value -webkit-meter-bar -webkit-meter-optimum-value -webkit-meter-suboptimum-value -webkit-meter-even-less-good-value -moz-placeholder file-selector-button cue grammar-error spelling-error target-text highlight part slotted details-content
n odd even of
button-face canvas canvastext linktext visitedtext activetext buttonface buttontext buttonborder field fieldtext highlighttext selecteditem selecteditemtext mark marktext graytext accentcolor accentcolortext -webkit-link -webkit-activelink
buttonhighlight buttonshadow activeborder activecaption appworkspace background captiontext inactiveborder inactivecaption inactivecaptiontext infobackground infotext menutext scrollbar threeddarkshadow threedface threedhighlight threedlightshadow threedshadow window windowframe windowtext -webkit-focus-ring-color
jump-none jump-start jump-end jump-both
horizontal vertical inline-axis block-axis
strict layout paint style inline-size size
transform filter backdrop-filter mix-blend-mode mask mask-image clip-path isolation rotate z-index position
ascent-override descent-override line-gap-override size-adjust font-family font-weight font-style font-stretch font-width unicode-range font-feature-settings font-variation-settings font-display syntax inherits initial-value
woff woff2 truetype opentype collection embedded-opentype svg svgz woff-variations woff2-variations truetype-variations opentype-variations variations tech format
safe-area-inset-top safe-area-inset-right safe-area-inset-bottom safe-area-inset-left
plaintext isolate-override embed bidi-override
bounding-box visiblepainted visiblefill visiblestroke painted
aria-hidden on off each-line hanging inline-start inline-end block-start block-end small-caption alternate alternate-reverse
last-baseline symbolic visiblestroke box fixed-position weight none-font loose over auto-phrase manual from-font under filled dot double-circle triangle sesame trim-start trim-end trim-both cap ex ideographic-ink cap-height ch-width ic-width ic-height ex-height light dark drop raise clone slice no-autospace grow shrink consistent per-line per-line-all space-all space-first inter-word inter-character distribute full-size-kana math-auto stylistic styleset character-variant swash ornaments annotation base-palette override-colors unicode balance-reverse
inline-math block-math auto-add
intersection around between overlap-join row-over-column column-over-row avoid avoid-column avoid-page avoid-region recto verso always
geometricprecision datetime-local textfield searchfield menulist menulist-button listbox progress-bar push-button square-button slider-horizontal base-select antialiased subpixel-antialiased scroll-state anchored block-size min-block-size max-block-size max-inline-size min-inline-size crispedges align clear wrap start text x-start x-end y-start y-end auto-flow border padding content separate ellipsis important infinite bgcolor face cellpadding cellspacing valign hspace vspace nowrap noshade rows cols bordercolor compact marginwidth marginheight leftmargin topmargin frameborder value reversed checkbox radio submit reset range file summary tel email number password date month week time
scroll-marker scroll-marker-group scroll-button target-current links tabs up down show hide
function dashed-function returns result alpha random element-shared flip-block flip-inline flip-start flip-x flip-y most-width most-height most-block-size most-inline-size fixed circle square disc none
""".split()

TAGS = """
a abbr acronym address applet area article aside audio b base basefont bdi bdo bgsound big blockquote body br button canvas caption center cite code col colgroup command data datalist dd del details dfn dialog dir div dl dt em embed fieldset figcaption figure font footer form frame frameset h1 h2 h3 h4 h5 h6 head header hgroup hr html i iframe img input ins kbd label legend li link listing main map mark marquee menu menuitem meta meter nav nobr noembed noframes noscript object ol optgroup option output p param picture plaintext pre progress q rb rp rt rtc ruby s samp script search section select slot small source span strike strong style sub summary sup svg table tbody td template textarea tfoot th thead time title tr track tt u ul var video wbr xmp
""".split()

# Longhands. '!' marks an inherited one.
LONG = """
color-scheme! direction! font-family! font-weight! font-style! font-stretch! math-depth! font-size! font-size-adjust! line-height! color!
letter-spacing! word-spacing! font-feature-settings! font-variation-settings! font-optical-sizing! font-kerning!
font-variant-ligatures! font-variant-caps! font-variant-numeric! font-variant-east-asian! font-variant-alternates! font-variant-position!
text-align! text-align-last! text-indent! text-transform! white-space-collapse! text-wrap-mode! text-wrap-style!
word-break! overflow-wrap! tab-size! text-shadow! -webkit-text-stroke-width! -webkit-text-stroke-color! -webkit-text-fill-color!
visibility! list-style-type! list-style-position! list-style-image! border-spacing! border-collapse! quotes!
writing-mode! text-orientation! text-combine-upright! caption-side! empty-cells! pointer-events! image-rendering! image-orientation! accent-color! -webkit-font-smoothing! -webkit-text-security! text-underline-offset! text-decoration-skip-ink!
line-break! hyphens! hyphenate-character! hyphenate-limit-chars! text-emphasis-style! text-emphasis-color! text-emphasis-position! text-underline-position! ruby-position! ruby-align! ruby-overhang! text-box-edge! text-fit!
font-palette! font-synthesis-weight! font-synthesis-style! font-synthesis-small-caps! font-variant-emoji! font-language-override! text-autospace! text-spacing-trim! text-justify! math-style! math-shift!
display container-type container-name appearance position top right bottom left inset-inline-start inset-inline-end z-index float clear box-sizing
width height min-width min-height max-width max-height aspect-ratio
margin-top margin-right margin-bottom margin-left margin-inline-start margin-inline-end
padding-top padding-right padding-bottom padding-left padding-inline-start padding-inline-end
border-top-width border-right-width border-bottom-width border-left-width border-inline-start-width border-inline-end-width
border-top-style border-right-style border-bottom-style border-left-style border-inline-start-style border-inline-end-style
border-top-color border-right-color border-bottom-color border-left-color border-inline-start-color border-inline-end-color
border-top-left-radius border-top-right-radius border-bottom-right-radius border-bottom-left-radius
border-start-start-radius border-start-end-radius border-end-end-radius border-end-start-radius
overflow-x overflow-y text-overflow -webkit-line-clamp vertical-align
flex-direction flex-wrap flex-line-count flex-grow flex-shrink flex-basis order
align-items align-self align-content justify-items justify-self justify-content row-gap column-gap
grid-template-columns grid-template-rows grid-template-areas grid-auto-columns grid-auto-rows grid-auto-flow
grid-row-start grid-column-start grid-row-end grid-column-end table-layout
background-color background-image background-position-x background-position-y background-size background-repeat background-origin background-clip background-attachment background-blend-mode
mask-image mask-position-x mask-position-y mask-size mask-repeat mask-origin mask-clip mask-mode mask-composite
box-shadow outline-width outline-style outline-color outline-offset opacity mix-blend-mode isolation zoom
filter backdrop-filter translate rotate scale transform transform-origin clip-path border-shape will-change contain content-visibility contain-intrinsic-width contain-intrinsic-height
text-decoration-line text-decoration-style text-decoration-color text-decoration-thickness text-decoration-inset
unicode-bidi text-box-trim box-decoration-break initial-letter
object-fit object-position
border-image-source border-image-slice border-image-width border-image-outset border-image-repeat
corner-top-left-shape corner-top-right-shape corner-bottom-right-shape corner-bottom-left-shape
perspective perspective-origin backface-visibility transform-style clip object-view-box resize field-sizing scroll-marker-group overflow-clip-margin -webkit-box-reflect scroll-target-group
offset-path offset-distance offset-rotate offset-anchor offset-position
shape-outside shape-margin shape-image-threshold anchor-name anchor-scope position-anchor position-area margin-trim baseline-source position-try-fallbacks
column-count column-width column-fill column-span
column-rule-width column-rule-style column-rule-color column-rule-break column-rule-inset-cap-start column-rule-inset-cap-end column-rule-inset-junction-start column-rule-inset-junction-end column-rule-visibility-items
row-rule-width row-rule-style row-rule-color row-rule-break row-rule-inset-cap-start row-rule-inset-cap-end row-rule-inset-junction-start row-rule-inset-junction-end row-rule-visibility-items
rule-overlap
column-height column-wrap break-before break-after break-inside orphans! widows!
content counter-reset counter-increment counter-set
-webkit-box-flex -webkit-box-orient -webkit-box-align -webkit-box-pack -webkit-box-direction -webkit-box-ordinal-group
animation-name animation-duration animation-delay animation-iteration-count animation-direction animation-fill-mode animation-play-state animation-timing-function animation-timeline
fill! fill-opacity! fill-rule! clip-rule! stroke! stroke-width! stroke-opacity! stroke-linecap! stroke-linejoin! stroke-miterlimit! stroke-dasharray! stroke-dashoffset!
text-anchor! paint-order! marker-start! marker-mid! marker-end! color-interpolation! shape-rendering! color-interpolation-filters!
stop-color stop-opacity flood-color flood-opacity lighting-color dominant-baseline! baseline-shift vector-effect transform-box mask-type
x y cx cy r rx ry d
""".split()

SHORT = """
all font font-variant margin padding border border-top border-right border-bottom border-left border-width border-style border-color border-radius
border-inline border-block border-inline-start border-inline-end border-inline-width border-inline-style border-inline-color border-block-width border-block-style border-block-color
margin-inline margin-block padding-inline padding-block inset inset-inline inset-block
overflow container flex flex-flow gap place-items place-content place-self grid grid-template grid-area grid-row grid-column
background background-position mask mask-position list-style text-decoration outline white-space text-wrap -webkit-text-stroke marker border-image corner-shape corner-top-shape corner-right-shape corner-bottom-shape corner-left-shape offset animation text-emphasis text-box font-synthesis contain-intrinsic-size columns position-try
column-rule row-rule rule rule-width rule-style rule-color rule-break rule-visibility-items
column-rule-inset column-rule-inset-start column-rule-inset-end column-rule-inset-cap column-rule-inset-junction row-rule-inset row-rule-inset-start row-rule-inset-end row-rule-inset-cap row-rule-inset-junction rule-inset rule-inset-start rule-inset-end rule-inset-cap rule-inset-junction
""".split()

# Other spellings of a longhand or shorthand.
ALIAS = dict(l.split() for l in """
-webkit-animation animation
-webkit-animation-name animation-name
-webkit-animation-duration animation-duration
-webkit-animation-delay animation-delay
-webkit-animation-iteration-count animation-iteration-count
-webkit-animation-direction animation-direction
-webkit-animation-fill-mode animation-fill-mode
-webkit-animation-play-state animation-play-state
-webkit-animation-timing-function animation-timing-function
contain-intrinsic-inline-size contain-intrinsic-width
contain-intrinsic-block-size contain-intrinsic-height
inline-size width
block-size height
min-inline-size min-width
min-block-size min-height
max-inline-size max-width
max-block-size max-height
margin-block-start margin-top
margin-block-end margin-bottom
padding-block-start padding-top
padding-block-end padding-bottom
inset-block-start top
inset-block-end bottom
border-block-start border-top
border-block-end border-bottom
border-block-start-width border-top-width
border-block-end-width border-bottom-width
border-block-start-style border-top-style
border-block-end-style border-bottom-style
border-block-start-color border-top-color
border-block-end-color border-bottom-color
overflow-inline overflow-x
overflow-block overflow-y
word-wrap overflow-wrap
page-break-before break-before
page-break-after break-after
page-break-inside break-inside
grid-gap gap
grid-row-gap row-gap
grid-column-gap column-gap
font-width font-stretch
-webkit-text-combine text-combine-upright
-epub-text-combine text-combine-upright
-webkit-hyphens hyphens
-webkit-box-decoration-break box-decoration-break
-webkit-hyphenate-character hyphenate-character
-webkit-line-break line-break
-webkit-text-emphasis text-emphasis
-webkit-text-emphasis-style text-emphasis-style
-webkit-text-emphasis-color text-emphasis-color
-webkit-text-emphasis-position text-emphasis-position
-webkit-text-decoration-skip-ink text-decoration-skip-ink
-webkit-background-clip background-clip
-webkit-background-origin background-origin
-webkit-background-size background-size
-webkit-mask mask
-webkit-mask-image mask-image
-webkit-mask-position mask-position
-webkit-mask-position-x mask-position-x
-webkit-mask-position-y mask-position-y
-webkit-mask-size mask-size
-webkit-mask-repeat mask-repeat
-webkit-mask-origin mask-origin
-webkit-mask-clip mask-clip
-webkit-mask-composite mask-composite
-webkit-backdrop-filter backdrop-filter
-webkit-filter filter
-webkit-transform transform
-webkit-transform-origin transform-origin
-webkit-box-shadow box-shadow
-webkit-appearance appearance
-webkit-box-sizing box-sizing
-webkit-border-radius border-radius
-webkit-border-top-left-radius border-top-left-radius
-webkit-border-top-right-radius border-top-right-radius
-webkit-border-bottom-left-radius border-bottom-left-radius
-webkit-border-bottom-right-radius border-bottom-right-radius
-webkit-flex flex
-webkit-flex-direction flex-direction
-webkit-flex-wrap flex-wrap
-webkit-flex-flow flex-flow
-webkit-flex-grow flex-grow
-webkit-flex-shrink flex-shrink
-webkit-flex-basis flex-basis
-webkit-order order
-webkit-align-items align-items
-webkit-align-self align-self
-webkit-align-content align-content
-webkit-justify-content justify-content
-webkit-opacity opacity
-webkit-clip-path clip-path
-webkit-backface-visibility backface-visibility
-webkit-perspective perspective
-webkit-perspective-origin perspective-origin
-webkit-transform-style transform-style
-webkit-border-image border-image
-webkit-font-feature-settings font-feature-settings
-webkit-margin-start margin-inline-start
-webkit-margin-end margin-inline-end
-webkit-padding-start padding-inline-start
-webkit-padding-end padding-inline-end
-webkit-text-decoration-line text-decoration-line
-webkit-margin-before margin-top
-webkit-padding-before padding-top
-webkit-border-before border-top
-webkit-border-before-width border-top-width
-webkit-border-before-style border-top-style
-webkit-border-before-color border-top-color
-webkit-margin-after margin-bottom
-webkit-padding-after padding-bottom
-webkit-border-after border-bottom
-webkit-border-after-width border-bottom-width
-webkit-border-after-style border-bottom-style
-webkit-border-after-color border-bottom-color
-webkit-border-start border-inline-start
-webkit-border-start-width border-inline-start-width
-webkit-border-start-style border-inline-start-style
-webkit-border-start-color border-inline-start-color
-webkit-border-end border-inline-end
-webkit-border-end-width border-inline-end-width
-webkit-border-end-style border-inline-end-style
-webkit-border-end-color border-inline-end-color
-webkit-logical-width width
-webkit-logical-height height
-webkit-min-logical-width min-width
-webkit-min-logical-height min-height
-webkit-max-logical-width max-width
-webkit-max-logical-height max-height
-webkit-column-count column-count
-webkit-column-gap column-gap
-webkit-column-rule column-rule
-webkit-column-rule-color column-rule-color
-webkit-column-rule-style column-rule-style
-webkit-column-rule-width column-rule-width
-webkit-column-span column-span
-webkit-column-width column-width
-webkit-columns columns
-webkit-column-break-before break-before
-webkit-column-break-after break-after
-webkit-column-break-inside break-inside
-webkit-writing-mode writing-mode
-epub-writing-mode writing-mode
-webkit-text-orientation text-orientation
-epub-text-orientation text-orientation
-epub-text-transform text-transform
-epub-word-break word-break
-epub-text-emphasis text-emphasis
-epub-text-emphasis-color text-emphasis-color
-epub-text-emphasis-style text-emphasis-style
-epub-caption-side caption-side
-webkit-ruby-position ruby-position
-webkit-shape-outside shape-outside
-webkit-shape-margin shape-margin
-webkit-shape-image-threshold shape-image-threshold
corner-start-start-shape corner-top-left-shape
corner-start-end-shape corner-top-right-shape
corner-end-end-shape corner-bottom-right-shape
corner-end-start-shape corner-bottom-left-shape
corner-block-start-shape corner-top-shape
corner-block-end-shape corner-bottom-shape
corner-inline-start-shape corner-left-shape
corner-inline-end-shape corner-right-shape
-webkit-text-decoration-style text-decoration-style
-webkit-text-decoration-color text-decoration-color
""".strip().splitlines())

# Properties Chrome has that change nothing here: valid in @supports, dropped otherwise.
IGNORED = """
align-tracks alignment-baseline animation-composition animation-range app-region buffered-rendering caret-color
caret-shape color-interpolation color-rendering
cursor font-palette font-size-adjust font-synthesis font-synthesis-weight
font-synthesis-style font-synthesis-small-caps font-variant-emoji forced-color-adjust hanging-punctuation hyphenate-character
hyphens interactivity interpolate-size line-break mask-border mask-type overflow-anchor
overscroll-behavior overscroll-behavior-x overscroll-behavior-y page
position-try-order position-visibility print-color-adjust -webkit-print-color-adjust
scroll-behavior scroll-margin scroll-margin-top scroll-margin-right scroll-margin-bottom scroll-margin-left scroll-padding scroll-padding-top scroll-padding-right scroll-padding-bottom scroll-padding-left scroll-snap-align scroll-snap-stop scroll-snap-type scroll-timeline scrollbar-color scrollbar-gutter scrollbar-width    shape-rendering speak
text-box text-box-edge text-box-trim  text-decoration-skip text-emphasis text-emphasis-color text-emphasis-position text-emphasis-style  text-rendering text-size-adjust -webkit-text-size-adjust text-spacing-trim text-underline-position touch-action transform-box  transition transition-behavior transition-delay transition-duration transition-property transition-timing-function
unicode-bidi user-select -webkit-user-select -webkit-user-drag -webkit-user-modify view-timeline view-transition-name -webkit-tap-highlight-color -webkit-locale
animation-range-end animation-range-start animation-trigger caret-animation dynamic-range-limit frame-sizing interest-delay interest-delay-end interest-delay-start overlay overscroll-behavior-block overscroll-behavior-inline page-margin-safety page-orientation reading-flow reading-order scroll-axis-lock scroll-initial-target
scroll-margin-block scroll-margin-block-end scroll-margin-block-start scroll-margin-inline scroll-margin-inline-end scroll-margin-inline-start scroll-padding-block scroll-padding-block-end scroll-padding-block-start scroll-padding-inline scroll-padding-inline-end scroll-padding-inline-start
scroll-timeline-axis scroll-timeline-name size timeline-scope timeline-trigger timeline-trigger-activation-range timeline-trigger-activation-range-end timeline-trigger-activation-range-start timeline-trigger-active-range timeline-trigger-active-range-end timeline-trigger-active-range-start timeline-trigger-name timeline-trigger-source trigger-scope
view-timeline-axis view-timeline-inset view-timeline-name view-transition-class view-transition-group view-transition-scope window-drag -webkit-app-region -webkit-rtl-ordering -webkit-text-decorations-in-effect
-webkit-transition -webkit-transition-delay -webkit-transition-duration -webkit-transition-property -webkit-transition-timing-function
""".split()

COLORS = """
aliceblue f0f8ff antiquewhite faebd7 aqua 00ffff aquamarine 7fffd4 azure f0ffff beige f5f5dc bisque ffe4c4 black 000000 blanchedalmond ffebcd blue 0000ff blueviolet 8a2be2 brown a52a2a burlywood deb887 cadetblue 5f9ea0 chartreuse 7fff00 chocolate d2691e coral ff7f50 cornflowerblue 6495ed cornsilk fff8dc crimson dc143c cyan 00ffff darkblue 00008b darkcyan 008b8b darkgoldenrod b8860b darkgray a9a9a9 darkgreen 006400 darkgrey a9a9a9 darkkhaki bdb76b darkmagenta 8b008b darkolivegreen 556b2f darkorange ff8c00 darkorchid 9932cc darkred 8b0000 darksalmon e9967a darkseagreen 8fbc8f darkslateblue 483d8b darkslategray 2f4f4f darkslategrey 2f4f4f darkturquoise 00ced1 darkviolet 9400d3 deeppink ff1493 deepskyblue 00bfff dimgray 696969 dimgrey 696969 dodgerblue 1e90ff firebrick b22222 floralwhite fffaf0 forestgreen 228b22 fuchsia ff00ff gainsboro dcdcdc ghostwhite f8f8ff gold ffd700 goldenrod daa520 gray 808080 green 008000 greenyellow adff2f grey 808080 honeydew f0fff0 hotpink ff69b4 indianred cd5c5c indigo 4b0082 ivory fffff0 khaki f0e68c lavender e6e6fa lavenderblush fff0f5 lawngreen 7cfc00 lemonchiffon fffacd lightblue add8e6 lightcoral f08080 lightcyan e0ffff lightgoldenrodyellow fafad2 lightgray d3d3d3 lightgreen 90ee90 lightgrey d3d3d3 lightpink ffb6c1 lightsalmon ffa07a lightseagreen 20b2aa lightskyblue 87cefa lightslategray 778899 lightslategrey 778899 lightsteelblue b0c4de lightyellow ffffe0 lime 00ff00 limegreen 32cd32 linen faf0e6 magenta ff00ff maroon 800000 mediumaquamarine 66cdaa mediumblue 0000cd mediumorchid ba55d3 mediumpurple 9370db mediumseagreen 3cb371 mediumslateblue 7b68ee mediumspringgreen 00fa9a mediumturquoise 48d1cc mediumvioletred c71585 midnightblue 191970 mintcream f5fffa mistyrose ffe4e1 moccasin ffe4b5 navajowhite ffdead navy 000080 oldlace fdf5e6 olive 808000 olivedrab 6b8e23 orange ffa500 orangered ff4500 orchid da70d6 palegoldenrod eee8aa palegreen 98fb98 paleturquoise afeeee palevioletred db7093 papayawhip ffefd5 peachpuff ffdab9 peru cd853f pink ffc0cb plum dda0dd powderblue b0e0e6 purple 800080 rebeccapurple 663399 red ff0000 rosybrown bc8f8f royalblue 4169e1 saddlebrown 8b4513 salmon fa8072 sandybrown f4a460 seagreen 2e8b57 seashell fff5ee sienna a0522d silver c0c0c0 skyblue 87ceeb slateblue 6a5acd slategray 708090 slategrey 708090 snow fffafa springgreen 00ff7f steelblue 4682b4 tan d2b48c teal 008080 thistle d8bfd8 tomato ff6347 turquoise 40e0d0 violet ee82ee wheat f5deb3 white ffffff whitesmoke f5f5f5 yellow ffff00 yellowgreen 9acd32
""".split()


def uniq(xs):
    return list(dict.fromkeys(xs))


def camel(w):
    neg = w == "-infinity"
    s = "".join(p[:1].upper() + p[1:] for p in re.split(r"[-_]", w) if p)
    s = "Neg" + s if neg else s
    return "N" + s if s[0].isdigit() else s


def strs(xs, per=8):
    q = [f'"{x}"' for x in xs]
    return "\n".join("    " + ", ".join(q[i:i + per]) + "," for i in range(0, len(q), per))


words = [""] + uniq(WORDS + TAGS)
names = ["Nil"] + [camel(w) for w in words[1:]]
dup = {n for n in names if names.count(n) > 1}
assert not dup, dup
size = 4096
assert len(words) < 1600, "ua.blood numbers its own blocks from there"
out = ["""namespace css

// Written by tools/gen_words.py.

/// Every keyword, function, unit, element and feature name the engine asks about.
@derive(Copy, Eq, Show)
pub enum W {"""]
for i in range(0, len(names)):
    out.append("    " + names[i])
out.append("}")
out.append(f"priv const WORD_COUNT: u64 = {len(words)}")
out.append(f"priv const WORD_NAMES: [str; {len(words)}] = [\n{strs(words)}\n]")
q = ["." + n for n in names]
out.append(f"priv const WORD_CODES: [W; {len(words)}] = [\n" + "\n".join("    " + ", ".join(q[i:i + 8]) + "," for i in range(0, len(q), 8)) + "\n]")
cn, cv = COLORS[::2], COLORS[1::2]
out.append(f"priv const COLOR_COUNT: u64 = {len(cn)}")
out.append(f"priv const COLOR_NAMES: [str; {len(cn)}] = [\n{strs(cn)}\n]")
out.append(f"priv const COLOR_RGB: [u32; {len(cn)}] = [\n" + "\n".join("    " + ", ".join("0x" + v for v in cv[i:i + 10]) + "," for i in range(0, len(cv), 10)) + "\n]")
(HERE / "words.blood").write_text("\n".join(out) + "\n")

long = [(p.rstrip("!"), p.endswith("!")) for p in LONG]
assert len({p for p, _ in long}) == len(long)
code = lambda p: "P_" + p.strip("-").upper().replace("-", "_")
out = ["namespace css\n\n// Written by tools/gen_words.py. Longhands come first, then shorthands, then names that are known and ignored.\n"]
n = 1
out.append("priv const P_NONE: u16 = 0")
ids = {}
for p, _ in long:
    ids[p] = n; out.append(f"priv const {code(p)}: u16 = {n}"); n += 1
out.append("/// A `--custom` property: its name is in the value.")
out.append(f"priv const P_CUSTOM: u16 = {n}"); n += 1
out.append(f"priv const LONGHANDS: u16 = {n}")
for p in SHORT:
    ids[p] = n; out.append(f"priv const {code(p)}: u16 = {n}"); n += 1
out.append(f"priv const P_IGNORED: u16 = {n}")
# Names that go by the writing mode carry a bit; the horizontal property is the rest of the code.
FLOW = 0x8000
out.append("/// On the code of a property that is named by the direction of lines and blocks: which side or\n/// axis it means has to be worked out, with the rest as the answer for horizontal lines.")
out.append(f"priv const FLOW: u16 = {FLOW}")
LOGICAL = tuple(f"-{s}{x}" for s in ("before", "after") for x in ("", "-width", "-style", "-color")) + ("logical-width", "logical-height", "start-shape", "end-shape")
flows = lambda a: a.startswith(("contain-intrinsic-inline", "contain-intrinsic-block", "overflow-inline", "overflow-block")) or "-block-" in a or a.startswith(("-webkit-", "corner-")) and a.endswith(LOGICAL) or a.endswith(("inline-size", "block-size"))
table = list(ids.items()) + [(a, ids[b] | (FLOW if flows(a) else 0)) for a, b in ALIAS.items()] + [(p, n) for p in uniq(IGNORED) if p not in ids]
assert len({a for a, _ in table}) == len(table)
first = ids["fill"]
own = [(p, 1 << (c - first)) for p, c in ids.items() if first <= c < ids[long[-1][0]] + 1]
own += [("color", 1 << 56), ("visibility", 1 << 57), ("fill-current", 1 << 58), ("stroke-current", 1 << 59)]
assert len(own) <= 60
out.append("// Bits of `Entry.own`.")
out += [f"pub const {code(p).replace('P_', 'OWN_', 1)}: u64 = {hex(b)}" for p, b in own]
out.append(f"priv const PROP_COUNT: u64 = {len(table)}")
out.append(f"priv const PROP_NAMES: [str; {len(table)}] = [\n{strs([a for a, _ in table], 5)}\n]")
out.append(f"priv const PROP_CODES: [u16; {len(table)}] = [\n" + "\n".join("    " + ", ".join(str(c) for _, c in table[i:i + 20]) + "," for i in range(0, len(table), 20)) + "\n]")
out.append(f"priv const INHERITED: [bool; {len(long) + 2}] = [\n" + "\n".join("    " + ", ".join(str(c).lower() for c in ([False] + [i for _, i in long] + [True])[k:k + 16]) + "," for k in range(0, len(long) + 2, 16)) + "\n]")
(HERE / "props.blood").write_text("\n".join(out) + "\n")
room = int(re.search(r"let slots: \[u32; (\d+)\]", (HERE / "build.blood").read_text())[1])
assert len(long) + 1 < room, "`slots` in build.blood is too short"
print(len(words), "words", len(table), "properties", len(long), "longhands")
