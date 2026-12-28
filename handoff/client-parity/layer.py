def edit(p, pairs):
    b=open(p,'rb').read().decode(); nl='\r\n' if '\r\n' in b else '\n'; b=b.replace('\r\n','\n')
    for a,c,n in pairs:
        assert b.count(a)==n,(p,a,b.count(a)); b=b.replace(a,c)
    open(p,'wb').write(b.replace('\n',nl).encode())
edit('post_volumes.blood',[('priv fn pv_object_package(','pub fn referenced_object_package(',1)])
b=open('post_volumes.blood','rb').read().replace(b'pv_object_package(',b'referenced_object_package(');open('post_volumes.blood','wb').write(b)
edit('umap_world.blood',[('                            info_name = lname\n','''                            // Two biomes each have a `Pine_Needles_LayerInfo`; only the package tells them apart.
                            info_name = referenced_object_package(pkg, oi)
''',1)])
edit('ground_clutter.blood',[('        id_names.push(ex.object_name.clone())\n','        id_names.push(referenced_object_package(pkg, i.to_i32() + 1i32))\n',1)])
