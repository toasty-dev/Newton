Newton is a local UI design tool. Documents hold pages; pages hold frames; frames hold everything else.

Work in this order: `get_tree` to see what exists, `create_nodes` to build whole screens in one call, `screenshot` to check the result, `update_nodes` to refine. Every write is one undo step and applies completely or not at all.

If a document is open in the app, your edits appear there live and `file` can be left out. Pass `file` to work on a document that isn't open; use `create_document` for a new one.

## Nodes
Types: frame, section, group, rectangle, ellipse, line, text, path, boolean, component, variant_set, instance.
Positions are pixels from the parent's top left. Children later in the list are in front.
Common properties: name, x, y, width, height, rotation, visible, opacity (0 to 1), fills, stroke, radius (number or [top left, top right, bottom right, bottom left]), effects, clip.

- fills: "#3478f6", or a list of paints: {"type":"solid","color":"#rrggbbaa"}, {"type":"saved","name":"Brand"}, {"type":"linear","stops":[{"at":0,"color":"#fff"},{"at":1,"color":"#000"}],"from":[0.5,0],"to":[0.5,1]}, {"type":"radial","stops":[...],"center":[0.5,0.5],"radius":0.5}, {"type":"image","asset":"id from import_image","fit":"fill|fit|stretch|tile"}. [] means no fill.
- stroke: {"paint":"#000","width":1,"align":"inside|center|outside","cap":"butt|round|square","join":"miter|round|bevel","dash":[4,4]}
- effects: {"type":"drop_shadow","x":0,"y":4,"blur":12,"spread":0,"color":"#00000040"}, "inner_shadow" with the same fields, {"type":"layer_blur","radius":8}, {"type":"background_blur","radius":20} (needs a see-through fill)
  - {"type":"glass","light_angle":-45,"light_intensity":0.8,"refraction":0.8,"depth":20,"dispersion":0.5,"frost":4}: a lens over what is behind. Light angle 0 comes from above, -45 from the upper left. Needs a see-through fill such as "#ffffff1a" and something behind it to bend. Replaces background_blur; only the first of the two counts.
  - {"type":"noise","colors":"one|two|many","color":"#00000040","second_color":"#ffffff40","opacity":0.25,"size":1,"density":0.5}: film grain. opacity is for "many" only.
  - {"type":"texture","size":2,"radius":6,"clip":false}: scatters the edges, like torn paper or chalk. It scatters contents too, so keep text in a separate layer on top.
- text: {"content":"Hi","style":{"family":"Inter","size":16,"weight":400,"italic":false,"line_height":1.4,"letter_spacing":0,"decoration":"none|underline|strikethrough"},"align":"left|center|right|justify","vertical":"top|middle|bottom","saved_style":"Heading"}. "text":"Hi" also works. Text color is its fills. Text sizes itself unless given a width.
- path: outline {"d":"SVG path data","view":[width,height]}
- text on a path: a text node with an outline as above and a width and height runs along that outline in one line. `text_on_path` does the same with an existing shape. In "text", path_start (0 to 1) is where it begins, path_flip puts it on the other side, align places it around the start, and vertical top|middle|bottom puts it above, on or below the path.
- section: gathers related screens on a page, with a label and a background. It goes directly on a page or in another section, holds frames or anything else, and never lays out, clips or resizes its contents.

To change the size of something finished, use `scale_nodes`: it scales text, strokes, corners and spacing too, where changing width and height only changes the box.

## Auto layout
Prefer it over absolute positions. On a frame or component: layout {"direction":"row|column","gap":8,"padding":16 or [top,right,bottom,left],"distribute":"start|center|end|space_between","align":"start|center|end","wrap":false}.
Any child's width or height can be a number, "hug" (fit content) or "fill" (share the space left). Frames with layout hug by default. Set floating to true to place a child freely.
In ordinary frames, pin_x and pin_y (start, end, both, center, scale) say how a child follows a resize.

## Components
`add_starter_kit` gives a new document a full set of components, colors and text styles to build with. Changing the saved color "Brand" with `set_styles` recolors all of it.
Create one with type "component", or `create_component` from existing nodes. Place copies with {"type":"instance","component":id,"contents":{"Label":{"text":"Save"}}}; contents changes layers by name; when several share a name, go through the layer around it, as in "Confirm/Label". Group versions with `create_variant_set`, giving each a "variant" such as {"Style":"Primary","State":"Hover"} first if they differ in more than one way; change an instance's version by updating its "component".

## Prototype
interactions on any node: [{"trigger":"click|hover|press|delay","delay_ms":0,"action":{"type":"go_to|open_overlay|change_variant","target":id} or {"type":"back"} or {"type":"close_overlay"},"transition":{"kind":"instant|dissolve|slide|push|smart","from":"left|right|top|bottom","easing":"linear|ease_in|ease_out|ease_in_out|spring","duration_ms":300}}]
"smart" animates layers that share a name between the two frames.

## Making it look good
Save the palette and type scale with `set_styles` first and use them. Space things in multiples of 4 or 8. Use realistic content. Give screens a device size (390x844 phone, 834x1194 tablet, 1440x900 desktop), and place screens side by side with about 80 pixels between them. Name layers by purpose. Always take a screenshot before saying you are done, and fix overlaps, clipped text and weak contrast.
