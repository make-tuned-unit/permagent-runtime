import {
  BufferGeometry, Color, DoubleSide, Float32BufferAttribute, MathUtils, Mesh, MeshBasicMaterial,
} from 'three';
import { notePosition } from './agoraTableModel';

type Point = [number, number, number];

/** A closed folio, with a raised flap and wax seal on both faces so the
 * silhouette and fold read from either seat. No text or message contents. */
export function createAgoraLetter(direction: number) {
  const positions: number[] = [], colors: number[] = [];
  const sent = direction > 0;
  const paper = new Color(sent ? 0xffd388 : 0x79ece5);
  const flap = new Color(sent ? 0xfff1c4 : 0xc6fff9);
  const edge = new Color(sent ? 0xb55b1c : 0x12676d);
  const seal = new Color(sent ? 0x147377 : 0xc47627);
  const triangle = (a: Point,b: Point,c: Point,color: Color) => {
    positions.push(...a,...b,...c);
    for(let i=0; i<3; i++) colors.push(color.r,color.g,color.b);
  };
  const width = 1.46, height = .94;
  const corners: Point[] = [[-width,height,0],[width,height,0],[width,-height,0],[-width,-height,0]];
  for (const sign of [-1,1]) {
    const [a,b,c,d] = corners.map(([x,y]) => [x,y,sign*.075] as Point);
    triangle(a,b,c,paper); triangle(c,d,a,paper);
    triangle(a,b,[0,-.42,sign*.13],edge);
    triangle([-width+.06,height,sign*.09],[width-.06,height,sign*.09],[0,-.24,sign*.17],flap);
    const rim = (i: number): Point => [.24*Math.cos(i*Math.PI/6),-.19+.24*Math.sin(i*Math.PI/6),sign*.18];
    for (let i=0;i<12;i++) triangle(rim(i),rim(i+1),[0,-.19,sign*.23],seal);
  }
  for(let i=0;i<4;i++) {
    const [x,y] = corners[i], [u,v] = corners[(i+1)%4];
    triangle([x,y,-.075],[x,y,.075],[u,v,-.075],edge);
    triangle([u,v,-.075],[x,y,.075],[u,v,.075],edge);
  }
  const geometry = new BufferGeometry();
  geometry.setAttribute('position',new Float32BufferAttribute(positions,3));
  geometry.setAttribute('color',new Float32BufferAttribute(colors,3));
  const mesh = new Mesh(geometry,new MeshBasicMaterial({vertexColors:true,side:DoubleSide,toneMapped:false}));
  mesh.name = 'Sealed table note';
  return mesh;
}

export function placeAgoraLetter(mesh: Mesh, direction: number, seconds: number) {
  const u = MathUtils.smoothstep(seconds,.35,1.67);
  const arc = Math.sin(Math.PI*u);
  const rise = MathUtils.smoothstep(seconds,.16,.34);
  const fade = 1-MathUtils.smoothstep(seconds,1.84,2.17);
  notePosition(mesh.position,direction,seconds);
  mesh.rotation.set(.18+.14*arc,direction*.58*(1-2*u),direction*(.18*arc-.06));
  mesh.scale.setScalar((.099+.033*arc)*rise*fade);
  mesh.visible = rise*fade>0;
}
